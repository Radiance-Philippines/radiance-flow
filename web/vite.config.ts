import tailwindcss from '@tailwindcss/vite';
import react from '@vitejs/plugin-react';
import { fileURLToPath } from 'node:url';
import { defineConfig } from 'vitest/config';

const flow = process.env.FLOW_URL ?? 'http://localhost:8787';

export default defineConfig({
    plugins: [react(), tailwindcss()],
    resolve: {
        alias: { '@': fileURLToPath(new URL('./src', import.meta.url)) },
    },
    // dev only: Flow runs beside the dev server; in production the app and Flow share one origin
    server: {
        proxy: {
            '/radiance.flow.v1.': { target: flow },
            '/auth': { target: flow },
            '/ws': { target: flow.replace('http', 'ws'), ws: true },
        },
    },
    build: { outDir: 'dist', emptyOutDir: true, target: 'es2022' },
    test: {
        environment: 'jsdom',
        globals: true,
        setupFiles: ['./src/test-setup.ts'],
        css: false,
    },
});
