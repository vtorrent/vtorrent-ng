import { useState } from 'react'
import { AlertCircle, CheckCircle, FilePlus2, FolderOpen, RefreshCw } from 'lucide-react'
import { formatInvokeError } from '../api'
import { createTorrent, type CreateTorrentResult } from '../hooks/useNode'

function formatSize(bytes: number): string {
  if (bytes >= 1_073_741_824) return (bytes / 1_073_741_824).toFixed(2) + ' GB'
  if (bytes >= 1_048_576) return (bytes / 1_048_576).toFixed(1) + ' MB'
  if (bytes >= 1024) return (bytes / 1024).toFixed(0) + ' KB'
  return bytes + ' B'
}

export default function TorrentCreatorPanel() {
  const [source, setSource] = useState('')
  const [announce, setAnnounce] = useState('')
  const [extraAnnounces, setExtraAnnounces] = useState('')
  const [output, setOutput] = useState('')
  const [pieceLengthKiB, setPieceLengthKiB] = useState('')
  const [isPrivate, setIsPrivate] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const [result, setResult] = useState<CreateTorrentResult | null>(null)

  const pickSource = async (kind: 'file' | 'directory') => {
    setError('')
    try {
      const { open } = await import('@tauri-apps/plugin-dialog')
      const selected = await open({
        title: kind === 'directory' ? 'Choose a source directory' : 'Choose a source file',
        directory: kind === 'directory',
        multiple: false,
      })
      if (typeof selected === 'string' && selected.trim()) setSource(selected)
    } catch (err) {
      setError(formatInvokeError(err, 'Could not open the file picker'))
    }
  }

  const pickOutput = async () => {
    setError('')
    try {
      const { save } = await import('@tauri-apps/plugin-dialog')
      const selected = await save({
        title: 'Save torrent as',
        defaultPath: output.trim() || undefined,
        filters: [{ name: 'Torrent', extensions: ['torrent'] }],
      })
      if (typeof selected === 'string' && selected.trim()) {
        setOutput(selected.toLowerCase().endsWith('.torrent') ? selected : `${selected}.torrent`)
      }
    } catch (err) {
      setError(formatInvokeError(err, 'Could not open the save dialog'))
    }
  }

  const submit = async () => {
    setError('')
    setResult(null)
    if (!source.trim() || !announce.trim() || !output.trim()) {
      setError('Source path, announce URL, and output path are required')
      return
    }
    let pieceLength: number | null = null
    if (pieceLengthKiB.trim()) {
      const kib = Number(pieceLengthKiB)
      if (!Number.isFinite(kib) || kib < 16 || kib > 16 * 1024) {
        setError('Piece length must be between 16 and 16384 KiB')
        return
      }
      pieceLength = Math.round(kib * 1024)
    }
    const announceList = extraAnnounces
      .split('\n')
      .map(line => line.trim())
      .filter(line => line.length > 0)
    setBusy(true)
    try {
      const created = await createTorrent({
        source: source.trim(),
        announce: announce.trim(),
        announceList,
        output: output.trim(),
        pieceLength,
        private: isPrivate,
      })
      setResult(created)
    } catch (err) {
      setError(formatInvokeError(err, 'Could not create the torrent'))
    } finally {
      setBusy(false)
    }
  }

  return (
    <div className="card space-y-3">
      <h2 className="text-sm font-medium text-gray-300 flex items-center gap-2">
        <FilePlus2 size={15} className="text-vtorrent-400" /> Create torrent
      </h2>
      <p className="text-xs text-gray-400">
        Build a BEP-3 .torrent file from a local file or directory. The source is
        hashed locally; nothing is uploaded.
      </p>

      <div className="grid gap-3 sm:grid-cols-2">
        <div className="sm:col-span-2">
          <label htmlFor="torrent-creator-source" className="label">Source path</label>
          <div className="flex flex-wrap items-center gap-2">
            <input
              id="torrent-creator-source"
              data-testid="torrent-creator-source"
              className="input-field font-mono text-xs flex-1 min-w-0"
              value={source}
              onChange={event => setSource(event.target.value)}
              placeholder="/absolute/path/to/file-or-directory"
              disabled={busy}
            />
            <button
              type="button"
              data-testid="torrent-creator-source-browse"
              className="btn-secondary text-xs flex items-center gap-1.5"
              onClick={() => pickSource('file')}
              disabled={busy}
            >
              <FolderOpen size={13} /> Browse
            </button>
            <button
              type="button"
              data-testid="torrent-creator-source-folder"
              className="btn-secondary text-xs"
              onClick={() => pickSource('directory')}
              disabled={busy}
            >
              Folder
            </button>
          </div>
        </div>
        <div className="sm:col-span-2">
          <label htmlFor="torrent-creator-announce" className="label">Announce URL</label>
          <input
            id="torrent-creator-announce"
            data-testid="torrent-creator-announce"
            className="input-field font-mono text-xs"
            value={announce}
            onChange={event => setAnnounce(event.target.value)}
            placeholder="http://127.0.0.1:8000/announce"
            disabled={busy}
          />
        </div>
        <div className="sm:col-span-2">
          <label htmlFor="torrent-creator-extra-announce" className="label">
            Additional announce URLs (one per line)
          </label>
          <textarea
            id="torrent-creator-extra-announce"
            data-testid="torrent-creator-extra-announce"
            className="input-field font-mono text-xs"
            rows={2}
            value={extraAnnounces}
            onChange={event => setExtraAnnounces(event.target.value)}
            placeholder="udp://backup.example:6969/announce"
            disabled={busy}
          />
        </div>
        <div>
          <label htmlFor="torrent-creator-output" className="label">Output .torrent path</label>
          <div className="flex items-center gap-2">
            <input
              id="torrent-creator-output"
              data-testid="torrent-creator-output"
              className="input-field font-mono text-xs flex-1 min-w-0"
              value={output}
              onChange={event => setOutput(event.target.value)}
              placeholder="/absolute/path/payload.torrent"
              disabled={busy}
            />
            <button
              type="button"
              data-testid="torrent-creator-output-browse"
              className="btn-secondary text-xs flex items-center gap-1.5"
              onClick={pickOutput}
              disabled={busy}
            >
              <FolderOpen size={13} /> Browse
            </button>
          </div>
        </div>
        <div>
          <label htmlFor="torrent-creator-piece-length" className="label">
            Piece length (KiB, optional)
          </label>
          <input
            id="torrent-creator-piece-length"
            data-testid="torrent-creator-piece-length"
            className="input-field font-mono text-xs"
            inputMode="numeric"
            value={pieceLengthKiB}
            onChange={event => setPieceLengthKiB(event.target.value.replace(/[^\d]/g, ''))}
            placeholder="256"
            disabled={busy}
          />
        </div>
        <label className="flex items-center gap-2 text-xs text-gray-300">
          <input
            type="checkbox"
            data-testid="torrent-creator-private"
            checked={isPrivate}
            onChange={event => setIsPrivate(event.target.checked)}
            disabled={busy}
          />
          Private torrent (no DHT/PEX)
        </label>
        <div className="flex items-end">
          <button
            type="button"
            data-testid="torrent-creator-submit"
            className="btn-primary text-xs flex items-center gap-2"
            onClick={submit}
            disabled={busy}
          >
            {busy && <RefreshCw size={13} className="animate-spin" />}
            {busy ? 'Creating…' : 'Create torrent'}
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
            <CheckCircle size={12} /> Torrent created
          </p>
          <dl className="grid gap-1 text-xs sm:grid-cols-2">
            <div>
              <dt className="text-gray-400">Info hash</dt>
              <dd className="font-mono text-gray-200 break-all" data-testid="torrent-creator-info-hash">
                {result.infoHash}
              </dd>
            </div>
            <div>
              <dt className="text-gray-400">Pieces</dt>
              <dd className="font-mono text-gray-200" data-testid="torrent-creator-pieces">
                {result.pieceCount} × {formatSize(result.pieceLength)}
              </dd>
            </div>
            <div>
              <dt className="text-gray-400">Total size</dt>
              <dd className="font-mono text-gray-200" data-testid="torrent-creator-total-size">
                {formatSize(result.totalSize)} ({result.fileCount} file
                {result.fileCount === 1 ? '' : 's'})
              </dd>
            </div>
            <div>
              <dt className="text-gray-400">Output</dt>
              <dd className="font-mono text-gray-200 break-all" data-testid="torrent-creator-output-path">
                {result.outputPath}
              </dd>
            </div>
          </dl>
        </div>
      )}
    </div>
  )
}
