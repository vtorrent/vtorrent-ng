import { defineConfig } from 'vitest/config'
import react from '@vitejs/plugin-react'

export default defineConfig({
  plugins: [react()],
  server: {
    port: 3000,
    strictPort: true,
    host: '0.0.0.0',
    allowedHosts: true,
  },
  build: {
    outDir: 'dist',
    // The desktop bundle embeds `dist` verbatim, so sourcemaps would ship to
    // every user. The repository is public, so nothing is disclosed by them —
    // they are 1.5 MB of installer weight for no benefit. Turn on temporarily
    // when debugging a built bundle.
    sourcemap: false,
  },
  test: {
    include: ['src/**/*.{test,spec}.{ts,tsx}'],
  },
})
