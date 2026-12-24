import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'
import wasm from 'vite-plugin-wasm'
import { resolve } from 'path'

// [https://github.com/vdesjs/vite-plugin-monaco-editor](https://github.com/vdesjs/vite-plugin-monaco-editor)
// Note: Using @monaco-editor/react which handles its own loading

export default defineConfig(({ mode }) => {
  const isProd = mode === 'production'

  return {
    plugins: [react(), wasm()],
    resolve: {
      alias: {
        '@': resolve(__dirname, 'src'),
        '@core': resolve(__dirname, 'src/core'),
        '@modules': resolve(__dirname, 'src/modules'),
        '@components': resolve(__dirname, 'src/components'),
        '@services': resolve(__dirname, 'src/services'),
        '@utils': resolve(__dirname, 'src/utils'),
        '@types': resolve(__dirname, 'src/types'),
        '@wasm': resolve(__dirname, 'src/wasm'),
        'hwda_wasm': resolve(__dirname, 'wasm-pkg/hwda_wasm.js'),
      },
    },
    server: {
      port: 3000,
      host: '0.0.0.0',
      proxy: {
        '/api': {
          target: 'http://localhost:8080',
          changeOrigin: true,
        },
      },
    },
    build: {
      target: 'es2022',
      // ZenFS's Async mixin detects replayed calls from stack frame names
      // (__patched__ / __replay__). esbuild's keepNames only sets the
      // function's .name property, not the stack frame name, so production
      // deadlocks rmdir/mv. Terser's keep_fnames preserves the real names.
      minify: 'terser',
      terserOptions: {
        keep_fnames: true,
      },
      rollupOptions: {
        output: {
          manualChunks: {
            'react-vendor': ['react', 'react-dom'],
            'render-vendor': ['regl'],
            'utils-vendor': ['comlink', 'idb', 'zustand', 'protobufjs'],
            'monaco-vendor': ['monaco-editor', '@monaco-editor/react'],
            'wasm-vendor': ['hwda_wasm'],
          },
        },
      },
    },
    worker: {
      format: 'es',
    },

    
    base: isProd ? '/' : '/',
  }
})
