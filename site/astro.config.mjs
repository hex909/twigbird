// @ts-check
import { defineConfig } from 'astro/config';
import tailwindcss from '@tailwindcss/vite';

// GitHub Pages serves a project's site at <owner>.github.io/<repository>.
export default defineConfig({
  site: 'https://hex909.github.io',
  base: '/twigbird',
  vite: {
    plugins: [tailwindcss()],
    // The icon and the version number are read from the app's own files, one folder up.
    server: { fs: { allow: ['..'] } },
  },
});
