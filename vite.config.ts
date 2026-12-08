import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import path from 'node:path';

// Tauri dev server uses a fixed port and fails instead of silently shifting,
// because devUrl in src-tauri/tauri.conf.json is hard-coded to :1420.
const host = process.env.TAURI_DEV_HOST;

export default defineConfig({
  plugins: [react()],

  // Tauri expects a fixed output; never clear the terminal it is logging into.
  clearScreen: false,

  resolve: {
    alias: {
      '@': path.resolve(__dirname, 'src'),
    },
  },

  server: {
    port: 1420,
    strictPort: true,
    // Tauri mobile (Android/iOS) dev needs the dev server exposed on the LAN.
    host: host || false,
    hmr: host
      ? {
          protocol: 'ws',
          host,
          port: 1421,
        }
      : undefined,
    watch: {
      // Rust sources are watched by cargo, not by Vite.
      ignored: ['**/src-tauri/**'],
    },
  },

  // Expose TAURI_ENV_* to the frontend so build-time platform checks work.
  envPrefix: ['VITE_', 'TAURI_ENV_'],

  build: {
    // Tauri v2 ships WebView2 (Chromium) on Windows and WebKit/WKWebView on
    // Linux, macOS and Android — target the oldest supported engine per platform.
    target: process.env.TAURI_ENV_PLATFORM === 'windows' ? 'chrome105' : 'safari13',
    minify: process.env.TAURI_ENV_DEBUG ? false : 'esbuild',
    sourcemap: Boolean(process.env.TAURI_ENV_DEBUG),
    chunkSizeWarningLimit: 1600,
  },
});
