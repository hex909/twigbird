// Facts about other apps go out of date. When you change one, check them all
// again at the sources below and update the versions and the date.
//
// VS Code: https://code.visualstudio.com/docs (sourcecontrol, configure/telemetry),
//          sizes from https://code.visualstudio.com/download
// Zed:     https://zed.dev/docs (git, telemetry, reference/all-settings),
//          sizes from https://github.com/zed-industries/zed/releases
//
// Opening time and memory were measured on one Mac, never taken from a website.
// To measure again: use new, empty settings for each app, open the same project,
// take turns between the apps while the Mac is idle and not in Low Power Mode,
// and add up the memory of all of an app's processes after one minute.
//
// Twigbird's memory is from the build after 0.1.0, which itself takes 160 MB. Don't
// put this page online before that version is released, and measure it once more then.
export const checked = '24 December 2026';

export const apps = [
  { name: 'Twigbird', version: '0.1.0' },
  { name: 'VS Code', version: '1.151.1' },
  { name: 'Zed', version: '1.33.0' },
];

export const measured = {
  versions: 'Twigbird 0.1.0, VS Code 1.151.1 and Zed 1.31.0',
  computer: 'an M1 Mac with 8 GB of memory',
};

type Row = { label: string; values: [string, string, string]; large?: boolean };

// Values are in the same order as the apps.
export const rows: Row[] = [
  { label: 'Download for a Mac with an Apple chip', values: ['4.2 MB', '320 MB', '96 MB'], large: true },
  { label: 'Time to open a window', values: ['0.3 s', '0.5 s', '0.5 s'], large: true },
  { label: 'Memory with a project open', values: ['32 MB', '830 MB', '150 MB'], large: true },
  { label: 'Built with', values: ['Rust', 'Electron', 'Rust'] },
  { label: 'License', values: ['MIT', 'Microsoft license, MIT source', 'GPL 3.0'] },
  { label: 'Usage data', values: ['None sent', 'Sent unless you turn it off', 'Sent unless you turn it off'] },
  { label: 'AI features', values: ['None', 'Built in, can be turned off', 'Built in, can be turned off'] },
  { label: 'Side-by-side diffs', values: ['Yes', 'Yes', 'Yes'] },
  { label: 'Undo the last commit', values: ['Yes', 'Yes', 'Yes'] },
  { label: 'Stage part of a file', values: ['No, whole files', 'Yes', 'Yes'] },
  { label: 'Push, pull and switch branches', values: ['No', 'Yes', 'Yes'] },
  { label: 'Code completion and debugger', values: ['No', 'Yes', 'Yes'] },
  { label: 'Built-in terminal', values: ['No', 'Yes', 'Yes'] },
  { label: 'Extensions', values: ['No', 'Yes', 'Yes'] },
];
