import { Link } from 'react-router-dom'
import { ArrowLeft, Wrench } from 'lucide-react'
import TorrentCreatorPanel from '../components/TorrentCreatorPanel'
import TorrentAdoptPanel from '../components/TorrentAdoptPanel'
import TorrentCatalogPanel from '../components/TorrentCatalogPanel'
import LocalTrackerPanel from '../components/LocalTrackerPanel'

export default function TorrentToolsPage() {
  return (
    <div className="p-6 space-y-6">
      <div className="flex items-center justify-between gap-3">
        <div>
          <h1 className="text-xl font-bold text-white flex items-center gap-2">
            <Wrench size={18} className="text-vtorrent-400" /> Torrent tools
          </h1>
          <p className="text-gray-400 text-sm mt-0.5">
            Create .torrent files, adopt existing downloads, and run a local tracker for test swarms.
          </p>
        </div>
        <Link to="/torrents" className="btn-secondary text-xs flex items-center gap-2">
          <ArrowLeft size={13} /> Back to torrents
        </Link>
      </div>

      <TorrentCreatorPanel />
      <TorrentAdoptPanel />
      <TorrentCatalogPanel />
      <LocalTrackerPanel />
    </div>
  )
}
