import { useState } from 'react'
import { describeError, isTauri } from '../api'
import {
  moveTorrent,
  setTorrentFilePriorities,
  setTorrentSequential,
  type TorrentFilePriority,
  type TorrentSession,
} from '../hooks/useNode'

const PRIORITIES: { value: TorrentFilePriority; label: string }[] = [
  { value: 'high', label: 'High' },
  { value: 'normal', label: 'Normal' },
  { value: 'low', label: 'Low' },
  { value: 'skip', label: 'Skip' },
]

function isTorrentFilePriority(value: string): value is TorrentFilePriority {
  return value === 'skip' || value === 'low' || value === 'normal' || value === 'high'
}

function formatSize(bytes: number): string {
  if (bytes >= 1_073_741_824) return (bytes / 1_073_741_824).toFixed(2) + ' GB'
  if (bytes >= 1_048_576) return (bytes / 1_048_576).toFixed(1) + ' MB'
  if (bytes >= 1024) return (bytes / 1024).toFixed(0) + ' KB'
  return bytes + ' B'
}

export default function TorrentFilesPanel({
  torrent,
  onSaved,
}: {
  torrent: TorrentSession
  onSaved: () => void
}) {
  const [priorities, setPriorities] = useState<TorrentFilePriority[]>(
    torrent.files.map(file => file.priority),
  )
  const [sequential, setSequential] = useState(torrent.sequential)
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const change = async (index: number, value: TorrentFilePriority) => {
    const next = priorities.map((priority, at) => (at === index ? value : priority))
    if (!next.some(priority => priority !== 'skip')) {
      setError('Select at least one file')
      return
    }
    const previous = priorities
    setPriorities(next)
    setSaving(true)
    setError(null)
    try {
      await setTorrentFilePriorities(torrent.id, next)
      onSaved()
    } catch (reason) {
      setPriorities(previous)
      setError(describeError(reason, 'Could not change file priorities'))
    } finally {
      setSaving(false)
    }
  }

  const pickAndMove = async () => {
    let target: string | null
    try {
      if (isTauri()) {
        const { open } = await import('@tauri-apps/plugin-dialog')
        const selected = await open({
          directory: true,
          multiple: false,
          title: 'Move torrent data to a folder',
        })
        target = typeof selected === 'string' ? selected : null
      } else {
        target = window.prompt('Move torrent data to directory')
      }
    } catch (reason) {
      setError(describeError(reason, 'Could not open the directory picker'))
      return
    }
    if (!target) return
    setSaving(true)
    setError(null)
    try {
      await moveTorrent(torrent.id, target)
      onSaved()
    } catch (reason) {
      setError(describeError(reason, 'Could not move torrent data'))
    } finally {
      setSaving(false)
    }
  }

  const changeSequential = async (value: boolean) => {
    const previous = sequential
    setSequential(value)
    setSaving(true)
    setError(null)
    try {
      await setTorrentSequential(torrent.id, value)
      onSaved()
    } catch (reason) {
      setSequential(previous)
      setError(describeError(reason, 'Could not change sequential download'))
    } finally {
      setSaving(false)
    }
  }

  return (
    <div className="mt-3 border-t border-navy-700/60 pt-3" data-testid="torrent-files-panel">
      <label className="flex items-center gap-2 text-xs text-gray-300 mb-2">
        <input
          type="checkbox"
          data-testid="torrent-sequential"
          checked={sequential}
          disabled={saving}
          onChange={event => void changeSequential(event.target.checked)}
        />
        Sequential download (request pieces in order)
      </label>
      <p className="text-xs text-gray-400 mb-2">
        Choose files to download. Skipped files may still contain data from pieces shared with
        selected files.
      </p>
      <ul className="space-y-1">
        {torrent.files.map((file, index) => (
          <li key={`${file.index}-${file.path}`} className="flex items-center gap-3 text-xs">
            <span className="min-w-0 flex-1 truncate text-gray-300" title={file.path}>
              {file.path}
            </span>
            <span className="font-mono text-gray-400">{formatSize(file.length)}</span>
            <select
              className="input-field text-xs py-1"
              value={priorities[index] ?? file.priority}
              disabled={saving}
              aria-label={`Priority for ${file.path}`}
              onChange={event => {
                const value = event.target.value
                if (isTorrentFilePriority(value)) {
                  void change(index, value)
                }
              }}
            >
              {PRIORITIES.map(priority => (
                <option key={priority.value} value={priority.value}>
                  {priority.label}
                </option>
              ))}
            </select>
          </li>
        ))}
      </ul>
      {error && <p className="text-xs text-red-400 mt-2">{error}</p>}
      <div className="mt-3 flex items-center justify-between gap-3 border-t border-navy-700/60 pt-3">
        <p className="text-xs text-gray-400">
          Move the complete payload to another folder.
        </p>
        <button
          type="button"
          data-testid="torrent-move"
          className="btn-secondary text-xs"
          disabled={saving}
          onClick={() => void pickAndMove()}
        >
          Move…
        </button>
      </div>
    </div>
  )
}
