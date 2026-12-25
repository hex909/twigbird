//! Draws what egui asks for with Metal, one tile of the window at a time.

use std::collections::HashMap;
use std::ffi::c_void;
use std::hash::{BuildHasher, Hash, Hasher};
use std::mem::size_of;
use std::ptr::NonNull;

use anyhow::{anyhow, Context as _, Result};
use eframe::egui::ahash::RandomState;
use eframe::egui::epaint::{textures::TexturesDelta, ImageDelta, Mesh, Primitive, Vertex};
use eframe::egui::{ClippedPrimitive, Color32, ImageData, TextureFilter, TextureId};
use eframe::egui::{TextureOptions, TextureWrapMode};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_foundation::NSString;
use objc2_metal::*;

use super::screen::TILE;

pub type Device = Retained<ProtocolObject<dyn MTLDevice>>;
pub type Texture = Retained<ProtocolObject<dyn MTLTexture>>;
type Buffer = Retained<ProtocolObject<dyn MTLBuffer>>;
type Sampler = Retained<ProtocolObject<dyn MTLSamplerState>>;

/// The same sums as egui's painter on other systems, so everything looks the
/// same: pixels of an image are mixed as light, colors are multiplied as they
/// are, and a little noise hides steps in soft shadows.
const SHADERS: &str = "
#include <metal_stdlib>
using namespace metal;

struct Corner { packed_float2 pos; packed_float2 uv; uchar4 color; };
struct Place { float2 origin; float2 size; float scale; };
struct Point { float4 position [[position]]; float2 uv; float4 color; };

vertex Point put(uint id [[vertex_id]],
                 const device Corner* corners [[buffer(0)]],
                 constant Place& tile [[buffer(1)]]) {
    Corner in = corners[id];
    float2 at = (float2(in.pos) * tile.scale - tile.origin) / tile.size;
    Point out;
    out.position = float4(2.0 * at.x - 1.0, 1.0 - 2.0 * at.y, 0.0, 1.0);
    out.uv = in.uv;
    out.color = float4(in.color) / 255.0;
    return out;
}

fragment float4 paint(Point in [[stage_in]],
                      texture2d<float> image [[texture(0)]],
                      texture2d<float> light [[texture(1)]],
                      sampler how [[sampler(0)]],
                      constant Place& tile [[buffer(0)]],
                      constant uint& letters [[buffer(1)]]) {
    float4 texel = image.sample(how, in.uv);
    float3 lit = light.sample(how, in.uv).rgb;
    lit = select(1.055 * pow(lit, 1.0 / 2.4) - 0.055, lit * 12.92, lit < 0.0031308);
    float4 color = in.color * (letters ? float4(lit.rrr, texel.r) : float4(lit, texel.a));
    float2 at = in.position.xy + tile.origin;
    float noise = fract(52.9829189 * fract(0.06711056 * at.x + 0.00583715 * at.y));
    color.rgb += (noise - 0.5) * 0.95 / 255.0;
    return color;
}
";

/// `Place` in the shaders.
#[repr(C)]
struct Place {
    origin: [f32; 2],
    size: [f32; 2],
    scale: f32,
    /// The shader language rounds the size up like this.
    rest: f32,
}

struct Image {
    texture: Texture,
    /// The same memory, read as light.
    light: Texture,
    /// Letters only need how much of a pixel they cover, a quarter of the memory.
    letters: bool,
    options: TextureOptions,
    /// Counts up when the whole image is new.
    version: u64,
}

/// A rectangle of pixels in the window: left, top, right, bottom.
type Area = [u32; 4];

fn overlap(a: Area, b: Area) -> Option<Area> {
    let both = [
        a[0].max(b[0]),
        a[1].max(b[1]),
        a[2].min(b[2]),
        a[3].min(b[3]),
    ];
    (both[0] < both[2] && both[1] < both[3]).then_some(both)
}

/// Triangles that share an image and a visible area.
struct Draw {
    image: TextureId,
    area: Area,
    /// Where they end in the order of the tile. They start where the last end.
    until: usize,
}

/// What one tile shows.
#[derive(Default)]
struct Part {
    /// Two parts with the same number look the same.
    look: u64,
    order: Vec<u32>,
    draws: Vec<Draw>,
}

pub struct Painter {
    pub device: Device,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    pipeline: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    images: HashMap<TextureId, Image>,
    versions: u64,
    samplers: HashMap<TextureOptions, Sampler>,
    hasher: RandomState,
    /// All corners of the frame, and for the tiles being drawn, their order.
    corners: Option<Buffer>,
    order: Option<Buffer>,
    parts: Vec<Part>,
    columns: usize,
    scale: f32,
    background: Color32,
}

impl Painter {
    pub fn new(background: Color32) -> Result<Self> {
        // SAFETY: returns a new device object or null.
        let device = unsafe { Retained::from_raw(MTLCreateSystemDefaultDevice()) }
            .context("this Mac has no graphics device that supports Metal")?;
        let queue = device.newCommandQueue().context("no Metal queue")?;

        let library = device
            .newLibraryWithSource_options_error(&NSString::from_str(SHADERS), None)
            .map_err(|e| anyhow!("the shaders do not compile: {e}"))?;
        let function = |name: &str| library.newFunctionWithName(&NSString::from_str(name));

        let descriptor = MTLRenderPipelineDescriptor::new();
        descriptor.setVertexFunction(function("put").as_deref());
        descriptor.setFragmentFunction(function("paint").as_deref());
        // SAFETY: attachment 0 always exists.
        let target = unsafe { descriptor.colorAttachments().objectAtIndexedSubscript(0) };
        target.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        target.setBlendingEnabled(true);
        target.setSourceRGBBlendFactor(MTLBlendFactor::One);
        target.setDestinationRGBBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
        target.setSourceAlphaBlendFactor(MTLBlendFactor::OneMinusDestinationAlpha);
        target.setDestinationAlphaBlendFactor(MTLBlendFactor::One);
        let pipeline = device
            .newRenderPipelineStateWithDescriptor_error(&descriptor)
            .map_err(|e| anyhow!("the shaders do not fit this Mac: {e}"))?;

        Ok(Self {
            device,
            queue,
            pipeline,
            images: HashMap::new(),
            versions: 0,
            samplers: HashMap::new(),
            hasher: RandomState::with_seeds(1, 2, 3, 4),
            corners: None,
            order: None,
            parts: Vec::new(),
            columns: 0,
            scale: 1.0,
            background,
        })
    }

    /// Takes in a new frame for a window of `size` pixels and sorts its
    /// triangles by tile.
    pub fn plan(
        &mut self,
        shapes: &[ClippedPrimitive],
        changes: &TexturesDelta,
        size: [usize; 2],
        scale: f32,
    ) -> Result<()> {
        for (id, change) in &changes.set {
            self.change_image(*id, change)?;
        }

        let columns = size[0].div_ceil(TILE[0]);
        let rows = size[1].div_ceil(TILE[1]);
        self.columns = columns;
        self.scale = scale;
        self.parts.resize_with(columns * rows, Part::default);
        let start = self.hasher.hash_one((scale.to_bits(), self.background));
        for part in &mut self.parts {
            part.look = start;
            part.order.clear();
            part.draws.clear();
        }

        let meshes = || {
            shapes.iter().filter_map(|shape| match &shape.primitive {
                Primitive::Mesh(mesh) if !mesh.indices.is_empty() => Some((shape.clip_rect, mesh)),
                _ => None,
            })
        };
        let corners: usize = meshes().map(|(_, mesh)| mesh.vertices.len()).sum();
        let buffer = room(
            &self.device,
            &mut self.corners,
            corners * size_of::<Vertex>(),
        )?;

        let mut first = 0;
        for (clip, mesh) in meshes() {
            // SAFETY: the buffer has room for all meshes together, and the
            // graphics chip is done with the previous frame.
            unsafe { fill(&buffer, first * size_of::<Vertex>(), &mesh.vertices) };
            let pixel = |value: f32, most: usize| {
                ((value * scale).round().max(0.0) as u32).min(most as u32)
            };
            let clip = [
                pixel(clip.min.x, size[0]),
                pixel(clip.min.y, size[1]),
                pixel(clip.max.x, size[0]),
                pixel(clip.max.y, size[1]),
            ];
            if clip[0] < clip[2] && clip[1] < clip[3] {
                self.sort(mesh, clip, first as u32);
            }
            first += mesh.vertices.len();
        }
        Ok(())
    }

    /// Hands the triangles of a mesh to the tiles they touch.
    fn sort(&mut self, mesh: &Mesh, clip: Area, first: u32) {
        let version = self
            .images
            .get(&mesh.texture_id)
            .map_or(0, |image| image.version);
        let looks = self.hasher.hash_one((mesh.texture_id, version));
        let tile = TILE.map(|side| side as u32);

        for corners in mesh.indices.chunks_exact(3) {
            let corners = [corners[0], corners[1], corners[2]];
            let points = corners.map(|i| mesh.vertices[i as usize]);
            let low =
                |f: fn(&Vertex) -> f32| points.iter().map(f).fold(f32::MAX, f32::min) * self.scale;
            let high =
                |f: fn(&Vertex) -> f32| points.iter().map(f).fold(f32::MIN, f32::max) * self.scale;
            let touched = overlap(
                clip,
                [
                    low(|v| v.pos.x).floor().max(0.0) as u32,
                    low(|v| v.pos.y).floor().max(0.0) as u32,
                    high(|v| v.pos.x).ceil().max(0.0) as u32,
                    high(|v| v.pos.y).ceil().max(0.0) as u32,
                ],
            );
            let Some(touched) = touched else { continue };

            let mut look = self.hasher.build_hasher();
            look.write_u64(looks);
            for point in &points {
                look.write_u64(pair(point.pos.x, point.pos.y));
                look.write_u64(pair(point.uv.x, point.uv.y));
                point.color.hash(&mut look);
            }
            let look = look.finish();

            for row in touched[1] / tile[1]..=(touched[3] - 1) / tile[1] {
                for column in touched[0] / tile[0]..=(touched[2] - 1) / tile[0] {
                    let part = &mut self.parts[row as usize * self.columns + column as usize];
                    let start = [column * tile[0], row * tile[1]];
                    let whole = [start[0], start[1], start[0] + tile[0], start[1] + tile[1]];
                    let Some(area) = overlap(clip, whole) else {
                        continue;
                    };
                    part.order.extend(corners.map(|i| i + first));
                    let until = part.order.len();
                    match part.draws.last_mut() {
                        Some(last) if last.image == mesh.texture_id && last.area == area => {
                            last.until = until
                        }
                        _ => {
                            part.draws.push(Draw {
                                image: mesh.texture_id,
                                area,
                                until,
                            });
                            part.look = self.hasher.hash_one((part.look, area));
                        }
                    }
                    part.look =
                        (part.look.rotate_left(5) ^ look).wrapping_mul(0x9E37_79B9_7F4A_7C15);
                }
            }
        }
    }

    pub fn look(&self, tile: usize) -> u64 {
        self.parts[tile].look
    }

    /// Draws tiles of the planned frame and waits until they are finished. Those marked `true` have
    /// only half as many pixels each way.
    pub fn draw(&mut self, tiles: &[(usize, (&Texture, bool))]) -> Result<()> {
        let order: usize = tiles
            .iter()
            .map(|(tile, _)| self.parts[*tile].order.len())
            .sum();
        let order_buffer = room(&self.device, &mut self.order, order * size_of::<u32>())?;
        let corner_buffer = room(&self.device, &mut self.corners, 0)?;
        let commands = self.queue.commandBuffer().context("no Metal commands")?;
        let [red, green, blue, alpha] = self.background.to_normalized_gamma_f32().map(f64::from);

        let mut first = 0;
        for (tile, (texture, coarse)) in tiles {
            // SAFETY: creating a description has no conditions, and attachment 0
            // always exists.
            let pass = unsafe { MTLRenderPassDescriptor::new() };
            let color = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
            color.setTexture(Some(texture));
            color.setLoadAction(MTLLoadAction::Clear);
            color.setClearColor(MTLClearColor {
                red,
                green,
                blue,
                alpha,
            });
            color.setStoreAction(MTLStoreAction::Store);
            let encoder = commands
                .renderCommandEncoderWithDescriptor(&pass)
                .context("no Metal encoder")?;

            let part = &self.parts[*tile];
            let origin = [tile % self.columns * TILE[0], tile / self.columns * TILE[1]];
            let place = Place {
                origin: origin.map(|side| side as f32),
                size: TILE.map(|side| side as f32),
                scale: self.scale,
                rest: 0.0,
            };
            encoder.setRenderPipelineState(&self.pipeline);
            // SAFETY: the pointers are valid for the given lengths, which match
            // what the shaders read, and the buffer has room for all tiles.
            unsafe {
                fill(&order_buffer, first * size_of::<u32>(), &part.order);
                encoder.setVertexBuffer_offset_atIndex(Some(&corner_buffer), 0, 0);
                encoder.setVertexBytes_length_atIndex(
                    NonNull::from(&place).cast(),
                    size_of_val(&place),
                    1,
                );
                encoder.setFragmentBytes_length_atIndex(
                    NonNull::from(&place).cast(),
                    size_of_val(&place),
                    0,
                );
            }

            let mut from = 0;
            for draw in &part.draws {
                let count = draw.until - from;
                let start = first + from;
                from = draw.until;
                let Some(image) = self.images.get(&draw.image) else {
                    continue;
                };
                let sampler = match self.samplers.get(&image.options) {
                    Some(sampler) => sampler,
                    None => {
                        let sampler = make_sampler(&self.device, image.options)?;
                        self.samplers.entry(image.options).or_insert(sampler)
                    }
                };
                let letters = u32::from(image.letters);
                let [left, top, right, bottom] = draw.area.map(|side| side as usize);
                let step = if *coarse { 2 } else { 1 };
                let (x, y) = ((left - origin[0]) / step, (top - origin[1]) / step);
                encoder.setScissorRect(MTLScissorRect {
                    x,
                    y,
                    width: (right - origin[0]).div_ceil(step) - x,
                    height: (bottom - origin[1]).div_ceil(step) - y,
                });
                // SAFETY: as above.
                unsafe {
                    encoder.setFragmentTexture_atIndex(Some(&image.texture), 0);
                    encoder.setFragmentTexture_atIndex(Some(&image.light), 1);
                    encoder.setFragmentSamplerState_atIndex(Some(sampler), 0);
                    encoder.setFragmentBytes_length_atIndex(
                        NonNull::from(&letters).cast(),
                        size_of_val(&letters),
                        1,
                    );
                    encoder
                        .drawIndexedPrimitives_indexCount_indexType_indexBuffer_indexBufferOffset(
                            MTLPrimitiveType::Triangle,
                            count,
                            MTLIndexType::UInt32,
                            &order_buffer,
                            start * size_of::<u32>(),
                        );
                }
            }
            encoder.endEncoding();
            first += part.order.len();
        }
        commands.commit();
        // SAFETY: the commands were just handed in.
        unsafe { commands.waitUntilCompleted() };
        Ok(())
    }

    /// Forgets images that the app no longer uses.
    pub fn forget(&mut self, images: &[TextureId]) {
        for id in images {
            self.images.remove(id);
        }
    }

    /// Gives back what only drawing needs.
    pub fn rest(&mut self) {
        self.corners = None;
        self.order = None;
        self.parts = Vec::new();
    }

    fn change_image(&mut self, id: TextureId, change: &ImageDelta) -> Result<()> {
        let [width, height] = change.image.size();
        let letters = matches!(change.image, ImageData::Font(_));
        if change.pos.is_none() {
            let (format, format_as_light) = if letters {
                (MTLPixelFormat::R8Unorm, MTLPixelFormat::R8Unorm_sRGB)
            } else {
                (MTLPixelFormat::RGBA8Unorm, MTLPixelFormat::RGBA8Unorm_sRGB)
            };
            // SAFETY: creating a description has no conditions.
            let descriptor = unsafe {
                MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                    format,
                    width.max(1),
                    height.max(1),
                    false,
                )
            };
            // Let go of the old one first, so there are never two.
            self.images.remove(&id);
            let texture = self
                .device
                .newTextureWithDescriptor(&descriptor)
                .context("no memory for an image")?;
            // SAFETY: the format differs only in how colors are read.
            let light = texture
                .newTextureViewWithPixelFormat(format_as_light)
                .context("no memory for an image")?;
            self.versions += 1;
            let version = self.versions;
            self.images.insert(
                id,
                Image {
                    texture,
                    light,
                    letters,
                    options: change.options,
                    version,
                },
            );
        }
        let Some(image) = self.images.get(&id) else {
            return Ok(());
        };
        let [x, y] = change.pos.unwrap_or([0, 0]);
        let area = MTLRegion {
            origin: MTLOrigin { x, y, z: 0 },
            size: MTLSize {
                width,
                height,
                depth: 1,
            },
        };
        let write = |bytes: *const c_void, row: usize| {
            if let Some(bytes) = NonNull::new(bytes.cast_mut()).filter(|_| width > 0 && height > 0)
            {
                // SAFETY: `bytes` holds `height` rows of `row` bytes, and egui only
                // changes parts that lie inside the image.
                unsafe {
                    image
                        .texture
                        .replaceRegion_mipmapLevel_withBytes_bytesPerRow(area, 0, bytes, row)
                };
            }
        };
        match &change.image {
            ImageData::Font(font) => {
                let covered: Vec<u8> = font.srgba_pixels(None).map(|c| c.a()).collect();
                write(covered.as_ptr().cast(), width);
            }
            ImageData::Color(color) => {
                write(color.pixels.as_ptr().cast(), width * size_of::<Color32>());
            }
        }
        Ok(())
    }
}

fn pair(a: f32, b: f32) -> u64 {
    u64::from(a.to_bits()) << 32 | u64::from(b.to_bits())
}

/// A buffer with at least `bytes` of room, kept between frames.
fn room(device: &Device, buffer: &mut Option<Buffer>, bytes: usize) -> Result<Buffer> {
    match buffer {
        Some(ready) if ready.length() >= bytes => Ok(ready.clone()),
        _ => {
            *buffer = None;
            let bytes = bytes.next_power_of_two().max(64 * 1024);
            let new = device
                .newBufferWithLength_options(
                    bytes,
                    MTLResourceOptions::MTLResourceStorageModeShared,
                )
                .context("no memory for shapes")?;
            Ok(buffer.insert(new).clone())
        }
    }
}

/// # Safety
/// `buffer` must have room for `items` after `offset`, and nothing may use it.
unsafe fn fill<T: Copy>(buffer: &Buffer, offset: usize, items: &[T]) {
    let start = buffer.contents().as_ptr().cast::<u8>().add(offset);
    std::ptr::copy_nonoverlapping(items.as_ptr().cast(), start, size_of_val(items));
}

fn make_sampler(device: &Device, options: TextureOptions) -> Result<Sampler> {
    let filter = |filter| match filter {
        TextureFilter::Nearest => MTLSamplerMinMagFilter::Nearest,
        TextureFilter::Linear => MTLSamplerMinMagFilter::Linear,
    };
    let edge = match options.wrap_mode {
        TextureWrapMode::ClampToEdge => MTLSamplerAddressMode::ClampToEdge,
        TextureWrapMode::Repeat => MTLSamplerAddressMode::Repeat,
        TextureWrapMode::MirroredRepeat => MTLSamplerAddressMode::MirrorRepeat,
    };
    let descriptor = MTLSamplerDescriptor::new();
    descriptor.setMagFilter(filter(options.magnification));
    descriptor.setMinFilter(filter(options.minification));
    descriptor.setSAddressMode(edge);
    descriptor.setTAddressMode(edge);
    device
        .newSamplerStateWithDescriptor(&descriptor)
        .context("no Metal sampler")
}
