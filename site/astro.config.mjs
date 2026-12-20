import { defineConfig } from 'astro/config';
import react from '@astrojs/react';
import tailwindcss from '@tailwindcss/vite';

export default defineConfig({
  site: 'https://xng.sahen.site',
  integrations: [react()],
  vite: {
    plugins: [tailwindcss()],
  },
});
