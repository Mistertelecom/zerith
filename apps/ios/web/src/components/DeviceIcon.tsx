import { Server } from 'lucide-react';

// The desktop's vendor marks (Simple Icons, CC0), one set for both apps.
const MARKS = import.meta.glob('../../../../../crates/zerith-desktop/frontend/src/assets/vendors/*.svg', {
  eager: true,
  query: '?raw',
  import: 'default',
}) as Record<string, string>;

/** `cisco_iosxe` → Cisco's mark; a plain device where there is none. */
export function DeviceIcon({ vendor, size = 15 }: { vendor: string | null; size?: number }) {
  const brand = vendor?.split('_')[0];
  const svg = brand ? Object.entries(MARKS).find(([path]) => path.endsWith(`/${brand}.svg`))?.[1] : undefined;
  if (!svg) return <Server size={size} aria-hidden="true" />;
  // Bundled files only, never content from a turn.
  return <span className="device-icon" style={{ width: size, height: size }} aria-hidden="true" dangerouslySetInnerHTML={{ __html: svg }} />;
}
