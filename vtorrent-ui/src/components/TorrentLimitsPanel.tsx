import { useState } from 'react'
import { describeError } from '../api'
import { setTorrentLimits, type TorrentSession } from '../hooks/useNode'

function draftFromBytes(bytes: number): string {
  return bytes > 0 ? String(Math.round(bytes / 1024)) : ''
}

export default function TorrentLimitsPanel({
  torrent,
  onSaved,
}: {
  torrent: TorrentSession
  onSaved: () => void
}) {
  const [download, setDownload] = useState(draftFromBytes(torrent.downloadLimitBytesPerSec))
  const [upload, setUpload] = useState(draftFromBytes(torrent.uploadLimitBytesPerSec))
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const save = async (event: React.FormEvent) => {
    event.preventDefault()
    const downloadBytes = Math.max(0, Math.round(Number(download) || 0) * 1024)
    const uploadBytes = Math.max(0, Math.round(Number(upload) || 0) * 1024)
    setSaving(true)
    setError(null)
    try {
      await setTorrentLimits(torrent.id, downloadBytes, uploadBytes)
      onSaved()
    } catch (reason) {
      setError(describeError(reason, 'Could not change torrent limits'))
    } finally {
      setSaving(false)
    }
  }

  return (
    <form
      onSubmit={save}
      className="mt-3 border-t border-navy-700/60 pt-3 space-y-2"
      data-testid="torrent-limits-panel"
    >
      <p className="text-xs text-gray-400">
        Per-torrent limits. Leave a field blank to inherit the global setting.
      </p>
      <div className="grid grid-cols-2 gap-3">
        <div>
          <label className="label" htmlFor={`torrent-download-limit-${torrent.id}`}>
            Download (KB/s)
          </label>
          <input
            id={`torrent-download-limit-${torrent.id}`}
            className="input-field"
            type="number"
            min={0}
            value={download}
            onChange={event => setDownload(event.target.value)}
            disabled={saving}
          />
        </div>
        <div>
          <label className="label" htmlFor={`torrent-upload-limit-${torrent.id}`}>
            Upload (KB/s)
          </label>
          <input
            id={`torrent-upload-limit-${torrent.id}`}
            className="input-field"
            type="number"
            min={0}
            value={upload}
            onChange={event => setUpload(event.target.value)}
            disabled={saving}
          />
        </div>
      </div>
      <button type="submit" className="btn-primary text-xs" disabled={saving}>
        {saving ? 'Saving…' : 'Save limits'}
      </button>
      {error && <p className="text-xs text-red-400">{error}</p>}
    </form>
  )
}
