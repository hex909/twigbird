// Facts about the app that more than one component needs.
import cargo from '../../../Cargo.toml?raw';

const version = cargo.match(/^version = "(.+)"$/m)?.[1];
if (!version) throw new Error('No version found in Cargo.toml');

const repo = 'https://github.com/hex909/twigbird';

export const app = {
  name: 'Twigbird',
  version,
  repo,
  license: `${repo}/blob/main/LICENSE`,
  issues: `${repo}/issues`,
  releases: `${repo}/releases/latest`,
  brew: 'brew install hex909/tap/twigbird',
  // The file name comes from packaging/package.sh.
  windows: `${repo}/releases/download/v${version}/twigbird-${version}-windows-x64.zip`,
};
