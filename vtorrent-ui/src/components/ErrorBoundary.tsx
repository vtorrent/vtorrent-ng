import { Component, type ErrorInfo, type ReactNode } from 'react'
import { AlertTriangle, RotateCcw } from 'lucide-react'

interface Props {
  children: ReactNode
}

interface State {
  error: Error | null
}

/**
 * Keeps a render failure from blanking the whole window.
 *
 * Without a boundary, any uncaught error in a page unmounts the React tree and
 * the desktop app shows nothing at all — with the wallet still unlocked behind
 * it and no way back except force-quitting. The fallback says the one thing a
 * wallet user needs to hear first (funds are on disk), offers a reload, and
 * shows the error so a report can be specific.
 *
 * This catches render errors only. Async failures are handled where they
 * happen, with their own messages.
 */
export default class ErrorBoundary extends Component<Props, State> {
  state: State = { error: null }

  static getDerivedStateFromError(error: Error): State {
    return { error }
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    // Keep the detail in the console for a bug report even after a reload.
    console.error('Unhandled UI error:', error, info.componentStack)
  }

  render() {
    const { error } = this.state
    if (!error) return this.props.children

    return (
      <div className="min-h-screen gradient-bg flex items-center justify-center p-6">
        <div className="max-w-lg w-full card space-y-4">
          <div className="flex items-center gap-2 text-amber-400">
            <AlertTriangle size={20} />
            <h1 className="text-lg font-semibold text-white">Something went wrong</h1>
          </div>

          <p className="text-sm text-gray-300">
            The interface hit an unexpected error. <strong>Your funds are safe</strong> — the
            wallet is stored on disk and nothing was sent. Reloading restarts the interface
            only; you will be asked for your passphrase again.
          </p>

          <pre className="text-xs text-gray-400 bg-navy-900/60 border border-vtorrent-900/30 rounded-lg p-3 overflow-auto whitespace-pre-wrap break-words">
            {error.message}
          </pre>

          <button
            onClick={() => window.location.reload()}
            className="flex items-center gap-2 px-4 py-2 rounded-lg bg-vtorrent-500/20 text-vtorrent-300 border border-vtorrent-500/30 hover:bg-vtorrent-500/30 transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-vtorrent-400"
          >
            <RotateCcw size={16} />
            Reload
          </button>
        </div>
      </div>
    )
  }
}
