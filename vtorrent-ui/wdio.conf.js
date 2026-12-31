import path from 'node:path'
import { fileURLToPath } from 'node:url'

const __dirname = path.dirname(fileURLToPath(import.meta.url))

export const config = {
  runner: 'local',
  hostname: '127.0.0.1',
  port: Number(process.env.TAURI_DRIVER_PORT || 4444),
  path: '/',
  specs: process.env.VTORRENT_E2E_SPEC
    ? [process.env.VTORRENT_E2E_SPEC]
    : ['./e2e/desktop.spec.js', './e2e/desktop-restart.spec.js'],
  maxInstances: 1,
  capabilities: [
    {
      maxInstances: 1,
      'tauri:options': {
        application: process.env.VTORRENT_DESKTOP_APP || path.resolve(__dirname, '../target/release/vtorrent-tauri'),
      },
    },
  ],
  logLevel: 'warn',
  framework: 'mocha',
  reporters: ['spec'],
  mochaOpts: {
    timeout: 300000,
  },
  waitforTimeout: 15000,
  connectionRetryTimeout: 120000,
}
