import { useTheme } from '../hooks/useTheme'

interface AppIconProps {
  size?: number
  className?: string
}

const LEGACY_ICON = encodeURIComponent(
  '<svg xmlns="http://www.w3.org/2000/svg" width="128" height="128" viewBox="0 0 128 128">'
  + '<rect width="128" height="128" rx="24" fill="#4a3131"/>'
  + '<text x="64" y="86" text-anchor="middle" font-size="52" font-weight="200" letter-spacing="4" '
  + 'fill="#ffffff" font-family="Inter, system-ui, sans-serif">VTR</text></svg>',
)

const MODERN_ICON = encodeURIComponent(
  '<svg xmlns="http://www.w3.org/2000/svg" width="128" height="128" viewBox="0 0 128 128">'
  + '<defs><linearGradient id="vtr-hex" x1="0" y1="0" x2="1" y2="1">'
  + '<stop offset="0" stop-color="#3ec5bc"/><stop offset="1" stop-color="#1d8880"/></linearGradient></defs>'
  + '<polygon points="64,6 116,35 116,93 64,122 12,93 12,35" fill="none" stroke="url(#vtr-hex)" stroke-width="9"/>'
  + '<text x="64" y="82" text-anchor="middle" font-size="36" font-weight="700" fill="#3ec5bc" '
  + 'font-family="Inter, system-ui, sans-serif">VTR</text></svg>',
)

/// Theme-aware app mark: hex monogram on modern, original espresso badge on
/// legacy. Follows the sidebar/welcome surfaces in both themes.
export default function AppIcon({ size = 64, className }: AppIconProps) {
  const { theme } = useTheme()
  const icon = theme === 'legacy' ? LEGACY_ICON : MODERN_ICON
  return (
    <img
      width={size}
      height={size}
      className={className}
      src={`data:image/svg+xml,${icon}`}
      alt="vTorrent"
      draggable={false}
    />
  )
}
