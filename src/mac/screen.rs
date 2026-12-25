//! The picture in the window, made of small tiles.
//!
//! A picture needs 4 bytes per pixel, 17 MB for our window on a Retina screen,
//! which makes it the largest thing in memory by far. macOS's own layer for this
//! keeps two or three of them, up to five while the window changes size, and
//! holds on to old ones for a while. Tiles fix all of that:
//! - they always have the same size, so a window of another size uses them again;
//! - only tiles that change need a second copy while the next frame is drawn;
//! - a tile with one plain color, like the empty part of a page, needs nothing;
//! - there is a limit for all tiles together, which even the largest screens keep to. It gets
//!   lower when the rest of the app needs a lot.

use std::collections::HashMap;
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::AnyObject;
use objc2::{class, msg_send, msg_send_id};
use objc2_foundation::{
    ns_string, CGPoint, CGRect, CGSize, NSDictionary, NSNumber, NSObject, NSString,
};
use objc2_metal::*;
use objc2_quartz_core::{CAEdgeAntialiasingMask, CALayer, CATransaction};

use super::memory;
use super::painter::{Device, Painter, Texture};

/// Pixels of one tile. 18 by 18 of them fill the screen of a MacBook.
pub const TILE: [usize; 2] = [160, 100];
/// How many tiles are drawn before the plain ones among them are used again.
const AT_ONCE: usize = 32;
/// The most pictures there can be, 64 KB each. Enough to draw all of a MacBook's screen while the
/// last frame is still on it. Larger screens change in more than one step.
const MOST: usize = 640;
/// From this many bytes for the whole app on, pictures are used again before new ones are made.
const PLENTY: u64 = 80_000_000;
/// From this many bytes on, new pictures are coarse.
const TOO_MUCH: u64 = 90_000_000;
/// How long the window server may keep a tile before we stop waiting for it.
const PATIENCE: Duration = Duration::from_millis(80);

type Surface = Retained<NSObject>;

/// The pixels of a tile, in memory that the window server can show directly.
struct Picture {
    surface: Surface,
    texture: Texture,
    /// Has only half as many pixels each way, see [`Screen::take`].
    coarse: bool,
    empty: bool,
}

struct Tile {
    at: [usize; 2],
    layer: Retained<CALayer>,
    /// What it shows, `None` for a new tile.
    look: Option<u64>,
    /// `None` when it has one plain color.
    picture: Option<Picture>,
}

enum Drawn {
    Picture(Picture),
    Plain(u32),
}

pub struct Screen {
    device: Device,
    root: Retained<CALayer>,
    grid: [usize; 2],
    scale: f64,
    tiles: Vec<Tile>,
    /// Pictures that nothing shows.
    spare: Vec<Picture>,
    spare_coarse: Vec<Picture>,
    /// Pictures that were replaced. The window server shows them until it gets to the new ones.
    leaving: Vec<Picture>,
    /// How many pictures exist, wherever they are. Coarse ones don't count.
    pictures: usize,
    plain: HashMap<u32, Surface>,
}

impl Screen {
    /// # Safety
    /// `view` must be the `NSView` of a window, on the main thread.
    pub unsafe fn new(device: Device, view: *mut AnyObject) -> Result<Self> {
        let root: Option<Retained<CALayer>> = msg_send_id![view, layer];
        let root = root.context("the window has no layer")?;
        let tiles = CALayer::new();
        // Rows count from the top, like everything in egui.
        tiles.setGeometryFlipped(!root.contentsAreFlipped());
        root.addSublayer(&tiles);
        Ok(Self {
            device,
            root: tiles,
            grid: [0, 0],
            scale: 0.0,
            tiles: Vec::new(),
            spare: Vec::new(),
            spare_coarse: Vec::new(),
            leaving: Vec::new(),
            pictures: 0,
            plain: HashMap::new(),
        })
    }

    /// Shows the frame that `painter` has planned.
    pub fn show(&mut self, painter: &mut Painter, size: [usize; 2], scale: f64) -> Result<()> {
        // Not before the last frame is on screen: until then its old tiles are in
        // use. This also keeps us from drawing more often than the screen shows.
        self.wait();

        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.fit(size, scale);
        let changed: Vec<usize> = (0..self.tiles.len())
            .filter(|&i| self.tiles[i].look != Some(painter.look(i)))
            .collect();
        let mut result = Ok(());
        for tiles in changed.chunks(AT_ONCE) {
            result = self.draw(painter, tiles);
            if result.is_err() {
                break;
            }
        }
        CATransaction::commit();
        if memory::used() > PLENTY {
            // Not only at rest: scrolling can go on for long.
            self.empty_spare();
            memory::tidy();
        }
        result
    }

    fn draw(&mut self, painter: &mut Painter, tiles: &[usize]) -> Result<()> {
        let mut pictures = Vec::with_capacity(tiles.len());
        for _ in tiles {
            pictures.push(self.take()?);
        }
        let targets = pictures.iter().map(|p| (&p.texture, p.coarse));
        let work: Vec<_> = tiles.iter().copied().zip(targets).collect();
        // What Metal made for these tiles goes away with them, and not after the last ones.
        autoreleasepool(|_| painter.draw(&work))?;

        for (&i, picture) in tiles.iter().zip(pictures) {
            let drawn = match picture.plain_color() {
                Some(color) => {
                    self.put_away(picture);
                    Drawn::Plain(color)
                }
                None => Drawn::Picture(picture),
            };
            let tile = &mut self.tiles[i];
            // A coarse tile gets another try with every frame.
            let coarse = matches!(&drawn, Drawn::Picture(picture) if picture.coarse);
            tile.look = (!coarse).then(|| painter.look(i));
            let (surface, picture) = match drawn {
                Drawn::Picture(picture) => (picture.surface.clone(), Some(picture)),
                Drawn::Plain(color) => (plain(&mut self.plain, color)?, None),
            };
            // SAFETY: a layer can show an `IOSurface`.
            unsafe { tile.layer.setContents(Some(&surface)) };
            if let Some(old) = std::mem::replace(&mut tile.picture, picture) {
                self.leaving.push(old);
            }
        }
        Ok(())
    }

    /// Lays out tiles for a window of `size` pixels.
    fn fit(&mut self, size: [usize; 2], scale: f64) {
        let grid = [size[0].div_ceil(TILE[0]), size[1].div_ceil(TILE[1])];
        if grid == self.grid && scale == self.scale {
            return;
        }
        let mut old: HashMap<[usize; 2], Tile> =
            self.tiles.drain(..).map(|tile| (tile.at, tile)).collect();
        let [width, height] = TILE.map(|side| side as f64 / scale);
        for row in 0..grid[1] {
            for column in 0..grid[0] {
                let at = [column, row];
                let tile = old.remove(&at).unwrap_or_else(|| {
                    let layer = CALayer::new();
                    layer.setOpaque(true);
                    // Soft edges would show as lines between the tiles.
                    layer.setEdgeAntialiasingMask(CAEdgeAntialiasingMask::empty());
                    self.root.addSublayer(&layer);
                    Tile {
                        at,
                        layer,
                        look: None,
                        picture: None,
                    }
                });
                let corner = CGPoint::new(column as f64 * width, row as f64 * height);
                tile.layer
                    .setFrame(CGRect::new(corner, CGSize::new(width, height)));
                tile.layer.setContentsScale(scale);
                self.tiles.push(tile);
            }
        }
        for tile in old.into_values() {
            tile.layer.removeFromSuperlayer();
            self.leaving.extend(tile.picture);
        }
        self.grid = grid;
        self.scale = scale;
    }

    /// A picture to draw on, which nothing shows. When memory gets short, first shows what is ready
    /// to get some back. If all of them are still needed then, this one gets a quarter of the
    /// pixels. That takes a screen with more than 5000 pixels a line, full of text.
    fn take(&mut self) -> Result<Picture> {
        // The last ones were used last, so they still have their memory.
        if self.spare.last().map_or(true, |picture| picture.empty) {
            let mut used = memory::used();
            if (self.pictures >= MOST || used > PLENTY) && !self.leaving.is_empty() {
                CATransaction::commit();
                CATransaction::flush();
                self.wait();
                CATransaction::begin();
                CATransaction::setDisableActions(true);
                used = memory::used();
            }
            let ready = self.spare.last().is_some_and(|picture| !picture.empty);
            if !ready && used > TOO_MUCH {
                return self.take_coarse();
            }
        }
        if let Some(mut picture) = self.spare.pop() {
            picture.set_empty(false);
            return Ok(picture);
        }
        if self.pictures >= MOST {
            return self.take_coarse();
        }
        self.pictures += 1;
        Picture::new(&self.device, false)
    }

    fn take_coarse(&mut self) -> Result<Picture> {
        match self.spare_coarse.pop() {
            Some(mut picture) => {
                picture.set_empty(false);
                Ok(picture)
            }
            None => Picture::new(&self.device, true),
        }
    }

    fn put_away(&mut self, picture: Picture) {
        match picture.coarse {
            true => self.spare_coarse.push(picture),
            false => self.spare.push(picture),
        }
    }

    /// Waits until the window server no longer shows what was replaced. A hidden
    /// window may never get there, so not for long.
    fn wait(&mut self) {
        let start = Instant::now();
        while self.leaving.iter().any(Picture::is_shown) && start.elapsed() < PATIENCE {
            sleep(Duration::from_micros(500));
        }
        for picture in std::mem::take(&mut self.leaving) {
            self.put_away(picture);
        }
    }

    /// Gives back what only the next frame needs. Returns whether another frame would look
    /// sharper.
    pub fn rest(&mut self) -> bool {
        self.wait();
        self.empty_spare();
        memory::tidy();
        let coarse = |tile: &Tile| tile.picture.as_ref().is_some_and(|picture| picture.coarse);
        memory::used() < PLENTY && self.tiles.iter().any(coarse)
    }

    fn empty_spare(&mut self) {
        for picture in self.spare.iter_mut().chain(&mut self.spare_coarse) {
            picture.set_empty(true);
        }
    }
}

impl Picture {
    fn new(device: &Device, coarse: bool) -> Result<Self> {
        let [width, height] = TILE.map(|side| if coarse { side / 2 } else { side });
        let surface = new_surface([width, height])?;
        // SAFETY: creating a description has no conditions.
        let descriptor = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                MTLPixelFormat::BGRA8Unorm,
                width,
                height,
                false,
            )
        };
        descriptor.setUsage(MTLTextureUsage::RenderTarget);
        // SAFETY: the surface has one plane with the size and format described.
        let texture: Option<Texture> = unsafe {
            msg_send_id![&**device, newTextureWithDescriptor: &*descriptor, iosurface: &*surface, plane: 0usize]
        };
        let texture = texture.context("no memory for the window")?;
        Ok(Self {
            surface,
            texture,
            coarse,
            empty: false,
        })
    }

    /// Gives the memory back to macOS, or takes it again. Dropping the picture is
    /// not enough: macOS keeps those for a while.
    fn set_empty(&mut self, empty: bool) {
        // Has no effect on what the graphics chip still holds on to, and it does that for a moment
        // after it is done. So this is worth another try later, for which it has to be ours again.
        if self.empty {
            self.set_purgeable(false);
        }
        if empty {
            self.set_purgeable(true);
        }
        self.empty = empty;
    }

    fn set_purgeable(&self, empty: bool) {
        let state: u32 = if empty { 2 } else { 0 };
        // SAFETY: a method of `IOSurface`; the old state may be null.
        let _: i32 = unsafe {
            msg_send![&self.surface, setPurgeable: state, oldState: std::ptr::null_mut::<u32>()]
        };
    }

    /// Whether the window server still shows this picture.
    fn is_shown(&self) -> bool {
        // SAFETY: a property of `IOSurface`.
        unsafe { msg_send![&self.surface, isInUse] }
    }

    /// The color of the picture, if it has only one.
    fn plain_color(&self) -> Option<u32> {
        let width = if self.coarse { TILE[0] / 2 } else { TILE[0] };
        read(&self.surface, |pixels, row| {
            let color = *pixels.first()?;
            pixels
                .chunks_exact(row)
                .all(|line| line[..width].iter().all(|pixel| *pixel == color))
                .then_some(color)
        })
    }
}

/// A tiny surface with one color. A tile stretches it to its own size.
fn plain(ready: &mut HashMap<u32, Surface>, color: u32) -> Result<Surface> {
    if let Some(surface) = ready.get(&color) {
        return Ok(surface.clone());
    }
    let surface = new_surface([16, 16])?;
    write(&surface, |pixels| pixels.fill(color));
    // There are only a few in use at any time.
    if ready.len() >= 64 {
        ready.clear();
    }
    ready.insert(color, surface.clone());
    Ok(surface)
}

fn new_surface([width, height]: [usize; 2]) -> Result<Surface> {
    const BGRA: u32 = u32::from_be_bytes(*b"BGRA");
    let keys = [
        ns_string!("IOSurfaceWidth"),
        ns_string!("IOSurfaceHeight"),
        ns_string!("IOSurfaceBytesPerElement"),
        ns_string!("IOSurfacePixelFormat"),
    ];
    let values = vec![
        NSNumber::new_usize(width),
        NSNumber::new_usize(height),
        NSNumber::new_usize(4),
        NSNumber::new_u32(BGRA),
    ];
    let properties: Retained<NSDictionary<NSString, NSNumber>> =
        NSDictionary::from_vec(&keys, values);
    // SAFETY: the names and types are the ones `IOSurface` documents.
    let surface: Option<Surface> = unsafe {
        let new: objc2::rc::Allocated<NSObject> = msg_send_id![class!(IOSurface), alloc];
        msg_send_id![new, initWithProperties: &*properties]
    };
    surface.context("no memory for the window")
}

const READ_ONLY: u32 = 1;

/// Looks at the pixels of a surface, `row` of them per line.
fn read<R>(surface: &Surface, look: impl FnOnce(&[u32], usize) -> R) -> R {
    // SAFETY: the pixels stay where they are between lock and unlock, and there
    // are `bytesPerRow` times `height` bytes of them.
    unsafe {
        let _: i32 =
            msg_send![surface, lockWithOptions: READ_ONLY, seed: std::ptr::null_mut::<u32>()];
        let (pixels, row) = pixels(surface);
        let result = look(std::slice::from_raw_parts(pixels, row.1), row.0);
        let _: i32 =
            msg_send![surface, unlockWithOptions: READ_ONLY, seed: std::ptr::null_mut::<u32>()];
        result
    }
}

fn write(surface: &Surface, change: impl FnOnce(&mut [u32])) {
    // SAFETY: as in `read`.
    unsafe {
        let _: i32 = msg_send![surface, lockWithOptions: 0u32, seed: std::ptr::null_mut::<u32>()];
        let (pixels, row) = pixels(surface);
        change(std::slice::from_raw_parts_mut(pixels, row.1));
        let _: i32 = msg_send![surface, unlockWithOptions: 0u32, seed: std::ptr::null_mut::<u32>()];
    }
}

/// Where the pixels are, how many there are in a line and in total.
unsafe fn pixels(surface: &Surface) -> (*mut u32, (usize, usize)) {
    let start: *mut std::ffi::c_void = msg_send![surface, baseAddress];
    let row: isize = msg_send![surface, bytesPerRow];
    let height: isize = msg_send![surface, height];
    let row = row as usize / 4;
    (start.cast(), (row, row * height as usize))
}

// The class `IOSurface` lives here.
#[link(name = "IOSurface", kind = "framework")]
extern "C" {}
