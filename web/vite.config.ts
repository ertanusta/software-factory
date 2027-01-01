import path from 'node:path'
import tailwindcss from '@tailwindcss/vite'
import vue from '@vitejs/plugin-vue'
import { defineConfig } from 'vite'

export default defineConfig({
  plugins: [vue(), tailwindcss()],
  resolve: {
    alias: { '@': path.resolve(__dirname, './src') },
  },
  server: {
    port: 5173,
    // Rust backend (server/), can be changed with SF_PORT
    proxy: {
      '/api': { target: `http://127.0.0.1:${process.env.SF_PORT ?? 7171}`, changeOrigin: true },
    },
  },
})
