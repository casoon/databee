// @ts-check
import casoonPages from '@casoon/pages-theme';
import { defineConfig } from 'astro/config';

// Project page: https://casoon.github.io/databee/ — `base` is the GitHub Pages path.
export default defineConfig({
  site: 'https://casoon.github.io/databee',
  base: '/databee/',
  integrations: [
    casoonPages({
      name: 'databee',
      casoon: { path: '/datenbank-entwicklung/', label: 'Datenbank-Entwicklung' },
      description:
        'Design databases as files you can diff, validate and review: PostgreSQL first, with CLI, MCP server and a visual editor.',
      tagline: 'Database design as reviewable files',
      repo: 'casoon/databee',
      license: 'MIT OR Apache-2.0',
      catalog: false,
      accent: { light: '#7F5200', dark: '#F5B400' },
      favicon: { svg: '/favicon.svg', appleTouch: '/apple-touch-icon.png' },
      logo: {
        light: '/databee-wordmark.svg',
        dark: '/databee-wordmark-dark.svg',
        alt: 'databee',
        height: 34,
      },
      showcase: false,
      useCases: false,
      mdxComponents: './src/mdx-components.ts',
      docsGroups: {
        'getting-started': 'Getting started',
        guides: 'Guides',
        concepts: 'Concepts',
        reference: 'Reference',
      },
    }),
  ],
});
