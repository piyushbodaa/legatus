// @ts-check
import { defineConfig } from 'astro/config';

export default defineConfig({
  site: 'https://legatus.piyushbodaa.com',
  devToolbar: { enabled: false },
  // Keep the spaces between words and links when a line wraps in the source.
  compressHTML: true,
});
