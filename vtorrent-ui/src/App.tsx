import { Routes, Route, Navigate, useNavigate } from 'react-router-dom'
import { WalletProvider, useWallet } from './hooks/useWallet'
import { NotificationsProvider } from './hooks/useNotifications'
import Toasts from './components/Toasts'
import WelcomePage from './pages/WelcomePage'
import ImportWizardPage from './pages/ImportWizardPage'
import CreateWalletPage from './pages/CreateWalletPage'
import RestoreBackupPage from './pages/RestoreBackupPage'
import DashboardPage from './pages/DashboardPage'
import ActivityPage from './pages/ActivityPage'
import SettingsPage from './pages/SettingsPage'
import SecurityCenterPage from './pages/SecurityCenterPage'
import TorrentPage from './pages/TorrentPage'
import TorrentToolsPage from './pages/TorrentToolsPage'
import DiscoverPage from './pages/DiscoverPage'
import ChatPage from './pages/ChatPage'
import TradePage from './pages/TradePage'
import StakingPage from './pages/StakingPage'
import EarningsPage from './pages/EarningsPage'
import GovernancePage from './pages/GovernancePage'
import NotificationsPage from './pages/NotificationsPage'
import LegacyClaimPage from './pages/LegacyClaimPage'
import BtcWalletPage from './pages/BtcWalletPage'
import Layout from './components/Layout'

function AppRoutes() {
  const { isUnlocked } = useWallet()

  return (
    <Routes>
      {/* Public routes (no wallet needed) */}
      <Route path="/" element={<WelcomePage />} />
      <Route path="/create" element={<CreateWalletPage />} />
      <Route path="/import" element={<ImportWizardPage />} />
      <Route path="/restore" element={<RestoreBackupPage />} />

      {/* Protected routes (wallet must be unlocked) */}
      <Route element={isUnlocked ? <Layout /> : <Navigate to="/" replace />}>
        <Route
          path="/dashboard"
          element={isUnlocked ? <DashboardPage /> : <Navigate to="/" replace />}
        />
        <Route
          path="/activity"
          element={isUnlocked ? <ActivityPage /> : <Navigate to="/" replace />}
        />
        <Route
          path="/settings"
          element={isUnlocked ? <SettingsPage /> : <Navigate to="/" replace />}
        />
        <Route
          path="/security"
          element={isUnlocked ? <SecurityCenterPage /> : <Navigate to="/" replace />}
        />
        <Route
          path="/torrents"
          element={isUnlocked ? <TorrentPage /> : <Navigate to="/" replace />}
        />
        <Route
          path="/discover"
          element={isUnlocked ? <DiscoverPage /> : <Navigate to="/" replace />}
        />
        <Route
          path="/chat"
          element={isUnlocked ? <ChatPage /> : <Navigate to="/" replace />}
        />
        <Route
          path="/torrents/tools"
          element={isUnlocked ? <TorrentToolsPage /> : <Navigate to="/" replace />}
        />
        <Route
          path="/trade"
          element={isUnlocked ? <TradePage /> : <Navigate to="/" replace />}
        />
        <Route
          path="/staking"
          element={isUnlocked ? <StakingPage /> : <Navigate to="/" replace />}
        />
        <Route
          path="/earnings"
          element={isUnlocked ? <EarningsPage /> : <Navigate to="/" replace />}
        />
        <Route
          path="/governance"
          element={isUnlocked ? <GovernancePage /> : <Navigate to="/" replace />}
        />
        <Route
          path="/notifications"
          element={isUnlocked ? <NotificationsPage /> : <Navigate to="/" replace />}
        />
        <Route
          path="/claim"
          element={isUnlocked ? <LegacyClaimPage /> : <Navigate to="/" replace />}
        />
        <Route
          path="/btc"
          element={isUnlocked ? <BtcWalletPage /> : <Navigate to="/" replace />}
        />
      </Route>

      {/* Fallback */}
      <Route path="*" element={<Navigate to="/" replace />} />
    </Routes>
  )
}

export default function App() {
  const navigate = useNavigate()
  return (
    <WalletProvider onLocked={() => navigate('/', { replace: true })}>
      <NotificationsProvider>
        <AppRoutes />
        <Toasts />
      </NotificationsProvider>
    </WalletProvider>
  )
}
