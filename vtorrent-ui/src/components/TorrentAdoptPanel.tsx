import { useState } from 'react'
import { AlertCircle, CheckCircle, FolderOpen, PackageCheck, RefreshCw } from 'lucide-react'
import { formatInvokeError } from '../api'
import { adoptTorrent, type AdoptTorrentResult } from '../hooks/useNode'

export default function TorrentAdoptPanel() {
  const [torrentPath, setTorrentPath] = useState('')
  const [downloadDir, setDownloadDir] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const [result, setResult] = useState<AdoptTorrentResult | null>(null)

  const pickTorrent = async () => {
    setError('')
    try {
      const { open } = await import('@tauri-apps/plugin-dialog')
      const selected = await open({
        title: 'Choose a .torrent file',
        filters: [{ name: 'Torrent', extensions: ['torrent'] }],
        directory: false,
        multiple: false,
      })
      if (typeof selected === 'string' && selected.trim()) setTorrentPath(selected)
    } catch (err) {
      setError(formatInvokeError(err, 'Could not open the file picker'))
    }
  }

  const pickDownloadDir = async () => {
    setError('')
    try {
      const { open } = await import('@tauri-apps/plugin-dialog')
      const selected = await open({
        title: 'Choose the download directory',
        directory: true,
        multiple: false,
      })
      if (typeof selected === 'string' && selected.trim()) setDownloadDir(selected)
    } catch (err) {
      setError(formatInvokeError(err, 'Could not open the folder picker'))
    }
  }

  const submit = async () => {
    setError('')
    setResult(null)
    if (!torrentPath.trim()) {
      setError('Torrent file path is required')
      return
    }
    setBusy(true)
    try {
      const adopted = await adoptTorrent(torrentPath.trim(), downloadDir.trim() || null)
      setResult(adopted)
    } catch (err) {
      setError(formatInvokeError(err, 'Could not adopt the existing torrent data'))
    } finally {
      setBusy(false)
    }
  }

  return (
    <div className="card space-y-3">
      <h2 className="text-sm font-medium text-gray-300 flex items-center gap-2">
        <PackageCheck size={15} className="text-vtorrent-400" /> Adopt existing data
      </h2>
      <p className="text-xs text-gray-400">
        Point an existing download at its .torrent so the node can seed it instead
        of downloading it again. Every piece hash is verified against the files on
        disk before the resume bitfield and ownership marker are written. Nothing
        is downloaded or repaired. Stop the torrent first and keep a backup.
      </p>

      <div className="grid gap-3 sm:grid-cols-2">
        <div className="sm:col-span-2">
          <label htmlFor="adopt-torrent-path" className="label">Torrent file</label>
          <div className="flex items-center gap-2">
            <input
              id="adopt-torrent-path"
              data-testid="adopt-torrent-path"
              className="input-field font-mono text-xs flex-1 min-w-0"
              value={torrentPath}
              onChange={event => setTorrentPath(event.target.value)}
              placeholder="/absolute/path/payload.torrent"
              disabled={busy}
            />
            <button
              type="button"
              data-testid="adopt-torrent-browse"
              className="btn-secondary text-xs flex items-center gap-1.5"
              onClick={pickTorrent}
              disabled={busy}
            >
              <FolderOpen size={13} /> Browse
            </button>
          </div>
        </div>
        <div className="sm:col-span-2">
          <label htmlFor="adopt-torrent-download-dir" className="label">
            Download directory (optional)
          </label>
          <div className="flex items-center gap-2">
            <input
              id="adopt-torrent-download-dir"
              data-testid="adopt-torrent-download-dir"
              className="input-field font-mono text-xs flex-1 min-w-0"
              value={downloadDir}
              onChange={event => setDownloadDir(event.target.value)}
              placeholder="Defaults to the running node's download directory"
              disabled={busy}
            />
            <button
              type="button"
              data-testid="adopt-torrent-browse-dir"
              className="btn-secondary text-xs flex items-center gap-1.5"
              onClick={pickDownloadDir}
              disabled={busy}
            >
              <FolderOpen size={13} /> Browse
            </button>
          </div>
        </div>
        <div className="flex items-center">
          <button
            type="button"
            data-testid="adopt-torrent-submit"
            className="btn-primary text-xs flex items-center gap-2"
            onClick={submit}
            disabled={busy}
          >
            {busy && <RefreshCw size={13} className="animate-spin" />}
            {busy ? 'Adopting…' : 'Adopt torrent'}
          </button>
        </div>
      </div>

      {error && (
        <p className="text-xs text-red-400 flex items-center gap-1.5" role="alert">
          <AlertCircle size={12} /> {error}
        </p>
      )}

      {result && (
        <div className="border border-emerald-700/40 rounded-xl p-3 space-y-1.5">
          <p className="text-xs text-emerald-400 flex items-center gap-1.5">
            <CheckCircle size={12} /> Torrent adopted
          </p>
          <dl className="grid gap-1 text-xs sm:grid-cols-2">
            <div>
              <dt className="text-gray-400">Info hash</dt>
              <dd className="font-mono text-gray-200 break-all" data-testid="adopt-torrent-info-hash">
                {result.infoHash}
              </dd>
            </div>
          </dl>
          <pre
            data-testid="adopt-torrent-output"
            className="text-xs font-mono text-gray-300 whitespace-pre-wrap break-all"
          >
            {result.output}
          </pre>
        </div>
      )}
    </div>
  )
}
