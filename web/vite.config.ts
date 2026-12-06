import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'
import tailwindcss from '@tailwindcss/vite'
import { cpSync, mkdirSync, readFileSync } from 'node:fs'
import { resolve } from 'node:path'

export default defineConfig({
  resolve: {alias:{"@":resolve("src/upstream"),"@shared":resolve("shared")}},
  plugins: [react(), tailwindcss(), {
    name: 'local-vditor-assets',
    configureServer(server) {
      server.middlewares.use('/vendor/vditor/dist', (request, response, next) => {
        const path = (request.url ?? '').split('?')[0]
        if (!/^\/(js|css|images)\/[a-zA-Z0-9_./-]+$/.test(path) || path.includes('..')) return next()
        try {
          const data = readFileSync(resolve('node_modules/vditor/dist', '.' + path))
          response.setHeader('Content-Type', path.endsWith('.js') ? 'text/javascript' : path.endsWith('.css') ? 'text/css' : 'application/octet-stream')
          response.end(data)
        } catch { next() }
      })
    },
    closeBundle() {
      // Keep the editor and its rendering dependencies available offline.
      const target = resolve('dist/vendor/vditor/dist')
      mkdirSync(target, { recursive: true })
      cpSync(resolve('node_modules/vditor/LICENSE'), resolve(target, '../LICENSE'))
      for (const directory of ['js', 'css', 'images']) {
        cpSync(resolve('node_modules/vditor/dist', directory), resolve(target, directory), { recursive: true })
      }
    },
  }],
  server: {
    port: 1111,
    host: '0.0.0.0',
    proxy: {
      '/api': 'http://127.0.0.1:3000',
      '/v1': 'http://127.0.0.1:3000',
      '/healthz': 'http://127.0.0.1:3000',
      '/readyz': 'http://127.0.0.1:3000'
    }
  },
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    rollupOptions: { output: { manualChunks(id) {
      if (id.includes('/node_modules/vditor/')) return 'editor'
      if (id.includes('/node_modules/')) return 'vendor'
    } } }
  }
})
