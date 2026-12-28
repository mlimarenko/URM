/// <reference types="vitest/config" />
import { fileURLToPath } from 'node:url';
import { readFileSync } from 'node:fs';
import { defineConfig, loadEnv } from 'vite';
import react from '@vitejs/plugin-react';
import tailwindcss from '@tailwindcss/vite';
import { tanstackRouter } from '@tanstack/router-plugin/vite';

const brandingLogoPath = fileURLToPath(
  new URL('../api/crates/urm-api/src/settings/branding.svg', import.meta.url),
);

function devProxy(mode: string): Record<string, string> {
  const env = loadEnv(mode, fileURLToPath(new URL('.', import.meta.url)), 'VITE_');
  return env.VITE_URM_MOCKS === 'on'
    ? {}
    : { '/api': 'http://localhost:8080', '/version': 'http://localhost:8080' };
}

export default defineConfig(({ mode }) => ({
  plugins: [
    {
      // URM-STUB(dev): MSW worker — неизменённый ресурс пакета, только dev, не часть production dist.
      name: 'urm-demo-worker',
      apply: 'serve',
      configureServer(server) {
        const worker = readFileSync(
          new URL('./node_modules/msw/lib/mockServiceWorker.js', import.meta.url),
        );
        server.middlewares.use('/mockServiceWorker.js', (_request, response) => {
          response.setHeader('Content-Type', 'text/javascript');
          response.end(worker);
        });
      },
    },
    tanstackRouter({
      target: 'react',
      routeTreeFileHeader: [],
      semicolons: true,
      quoteStyle: 'single',
    }),
    react(),
    tailwindcss(),
  ],
  server: {
    proxy: devProxy(mode),
    fs: {
      // Demo fixtures share the API's trusted image, not a second logo copy.
      allow: [
        fileURLToPath(new URL('.', import.meta.url)),
        brandingLogoPath,
        // Vite validates the physical path and the raw-import ID separately.
        `${brandingLogoPath}?raw`,
      ],
    },
  },
  resolve: {
    alias: {
      '@': fileURLToPath(new URL('./src', import.meta.url)),
    },
  },
  build: {
    rollupOptions: {
      input: {
        index: fileURLToPath(new URL('./index.html', import.meta.url)),
        swagger: fileURLToPath(new URL('./swagger.html', import.meta.url)),
      },
    },
    // Produced for symbolication but never referenced from the served assets.
    sourcemap: 'hidden',
  },
  test: {
    environment: 'jsdom',
    globals: false,
    setupFiles: ['./src/test/setup.ts'],
    include: ['src/**/*.test.{ts,tsx}', 'scripts/**/*.test.ts'],
    css: true,
    // ci-medium guarantees one CPU; four is only its burst ceiling. Avoid
    // dividing that guaranteed CPU among four wall-clock-bounded test workers.
    maxWorkers: 1,
    testTimeout: process.env.CI ? 20_000 : 5_000,
    coverage: {
      provider: 'v8',
      reporter: [
        'text',
        ['lcov', { projectRoot: fileURLToPath(new URL('../..', import.meta.url)) }],
      ],
      reportsDirectory: './coverage',
      include: ['src/**/*.{ts,tsx}'],
      exclude: ['src/**/*.test.{ts,tsx}', 'src/test/**', 'src/main.tsx', 'src/vite-env.d.ts'],
    },
  },
}));
