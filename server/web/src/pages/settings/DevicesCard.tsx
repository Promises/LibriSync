import { useEffect, useRef, useState } from 'react';
import { useMutation, useQueryClient } from '@tanstack/react-query';
import QRCode from 'qrcode';
import { RefreshCw, Smartphone, Unplug } from 'lucide-react';
import { devicesApi } from '../../api/endpoints';
import { keys, useDevices } from '../../api/queries';
import type { DeviceView, PairingCode } from '../../api/types';
import { BASE } from '../../base';
import { Badge } from '../../components/Badge';
import { Button } from '../../components/Button';
import { Card } from '../../components/Card';
import { useConfirm } from '../../components/Confirm';
import { CopyButton } from '../../components/CopyButton';
import { Banner, EmptyState, ErrorState, SkeletonRows } from '../../components/Feedback';
import { toast } from '../../components/Toast';
import { useNow } from '../../hooks/useNow';
import { formatDate, formatDuration, formatRelative } from '../../lib/format';
import styles from './DevicesCard.module.css';

/** The link the LibriSync app opens (deep link or in-app QR scanner). */
export function pairingLink(serverUrl: string, code: string): string {
  return `librisync://pair?url=${encodeURIComponent(serverUrl)}&code=${encodeURIComponent(code)}`;
}

/**
 * Whether a host name is only reachable on a private network: localhost, mDNS and home
 * names, RFC 1918 / CGNAT (Tailscale) / link-local IPv4, and loopback / ULA / link-local
 * IPv6. Plain http to such a host doesn't cross the internet.
 */
export function isPrivateHost(hostname: string): boolean {
  const host = hostname.toLowerCase().replace(/^\[|\]$/g, '');
  if (host === 'localhost' || /\.(local|lan|home\.arpa|internal|localhost)$/.test(host) || (!host.includes('.') && !host.includes(':'))) {
    return true;
  }
  const v4 = /^(\d+)\.(\d+)\.(\d+)\.(\d+)$/.exec(host);
  if (v4) {
    const [a, b] = [Number(v4[1]), Number(v4[2])];
    return a === 10 || a === 127 || (a === 172 && b >= 16 && b <= 31) || (a === 192 && b === 168) || (a === 169 && b === 254) || (a === 100 && b >= 64 && b <= 127);
  }
  return host === '::1' || /^f[cd][0-9a-f]{2}:/.test(host) || /^fe[89ab][0-9a-f]:/.test(host);
}

/** Problems with the address a phone will be given, for the pairing panel. */
export function pairingUrlWarnings(serverUrl: string, browserUrl: string): string[] {
  const warnings: string[] = [];
  let url: URL | null = null;
  try {
    url = new URL(serverUrl);
  } catch {
    return ['This is not a valid address. Check the External URL under Settings → General.'];
  }
  if (url.protocol === 'http:' && !isPrivateHost(url.hostname)) {
    warnings.push(
      "This is a plain http:// address on the internet, so the phone's access token would travel unencrypted. Put the server behind HTTPS and set that address as the External URL under Settings → General.",
    );
  }
  if (serverUrl.replace(/\/+$/, '') !== browserUrl.replace(/\/+$/, '')) {
    warnings.push(`This is not the address this browser is using (${browserUrl}). Make sure the phone can reach it.`);
  }
  return warnings;
}

/** "ABCD-EFGH": easier to read out; the server ignores the dash. */
function displayCode(code: string): string {
  return code.length === 8 ? `${code.slice(0, 4)}-${code.slice(4)}` : code;
}

function useQrSvg(text: string): string | null {
  const [svg, setSvg] = useState<string | null>(null);
  useEffect(() => {
    let cancelled = false;
    // Black on white whatever the theme: scanners need the contrast.
    QRCode.toString(text, { type: 'svg', errorCorrectionLevel: 'M', margin: 2, color: { dark: '#000000', light: '#ffffff' } })
      .then((s) => !cancelled && setSvg(s))
      .catch(() => !cancelled && setSvg(null));
    return () => {
      cancelled = true;
    };
  }, [text]);
  return svg;
}

function PairingPanel({
  pairing,
  onRenew,
  renewing,
  onClose,
}: {
  pairing: PairingCode;
  onRenew: () => void;
  renewing: boolean;
  onClose: () => void;
}) {
  const now = useNow();
  const browserUrl = `${window.location.origin}${BASE}`;
  const serverUrl = pairing.url ?? browserUrl;
  const warnings = pairingUrlWarnings(serverUrl, browserUrl);
  const link = pairingLink(serverUrl, pairing.code);
  const svg = useQrSvg(link);
  const left = Math.max(0, (new Date(pairing.expiresAt).getTime() - now) / 1000);
  const expired = left <= 0;

  return (
    <div className={styles.pairing} aria-live="polite">
      <div className={expired ? `${styles.qr} ${styles.qrExpired}` : styles.qr}>
        {svg ? (
          <img src={`data:image/svg+xml;utf8,${encodeURIComponent(svg)}`} alt="Pairing QR code" width={200} height={200} />
        ) : (
          <span className={styles.qrPlaceholder} />
        )}
      </div>
      <div className={styles.pairingText}>
        <p className={styles.lead}>
          In the LibriSync app, open <strong>Settings → Connect to LibriSync Server</strong> and scan this code, or enter
          the address and code by hand.
        </p>
        <dl className={styles.manual}>
          <div>
            <dt>Server address</dt>
            <dd>
              <code className={styles.url}>{serverUrl}</code>
              <CopyButton text={serverUrl} iconOnly label="Copy server address" />
            </dd>
            <dd className={styles.source}>
              {pairing.url
                ? 'The External URL from Settings → General; the QR code carries this address.'
                : "This browser's address; the QR code carries it. If phones reach the server at another address, set the External URL under Settings → General."}
            </dd>
          </div>
          <div>
            <dt>Pairing code</dt>
            <dd>
              <code className={styles.code}>{displayCode(pairing.code)}</code>
              <CopyButton text={pairing.code} iconOnly label="Copy pairing code" />
            </dd>
          </div>
        </dl>
        {warnings.map((w) => (
          <Banner key={w} tone="warning" title={w} />
        ))}
        <p className={expired ? styles.expired : styles.expiry}>
          {expired ? 'This code has expired.' : `Valid for ${formatDuration(left)}, for one phone.`}
        </p>
        <div className={styles.pairingActions}>
          <Button icon={<RefreshCw size={16} />} onClick={onRenew} loading={renewing} variant={expired ? 'primary' : 'secondary'}>
            New code
          </Button>
          <Button variant="ghost" onClick={onClose}>
            Close
          </Button>
        </div>
      </div>
    </div>
  );
}

function DeviceRow({ device, now, onRevoke }: { device: DeviceView; now: number; onRevoke: () => void }) {
  return (
    <li className={styles.device}>
      <Smartphone size={20} className={styles.deviceIcon} aria-hidden />
      <div className={styles.deviceText}>
        <p className={styles.deviceName}>
          {device.name}
          <Badge tone="neutral">{device.platform}</Badge>
        </p>
        <p className={styles.deviceSub}>
          Paired {formatDate(device.createdAt)} · last seen {formatRelative(device.lastSeen, now)}
        </p>
      </div>
      <Button variant="ghost" size="sm" icon={<Unplug size={16} />} onClick={onRevoke}>
        Revoke
      </Button>
    </li>
  );
}

/** Settings → Devices: phones paired with this server (CONNECTED_MODE.md). */
export function DevicesCard() {
  const devices = useDevices();
  const client = useQueryClient();
  const confirm = useConfirm();
  const now = useNow();
  const [pairing, setPairing] = useState<PairingCode | null>(null);
  // Devices already paired when the code was shown; a new one means the code was used.
  const known = useRef<Set<string>>(new Set());

  const create = useMutation({
    mutationFn: devicesApi.createPairing,
    meta: { errorTitle: 'Could not create a pairing code' },
    onSuccess: (code) => {
      known.current = new Set((devices.data ?? []).map((d) => d.id));
      setPairing(code);
    },
  });

  const revoke = useMutation({
    mutationFn: devicesApi.revoke,
    meta: { errorTitle: 'Could not revoke the device' },
    onSuccess: () => {
      void client.invalidateQueries({ queryKey: keys.devices });
      void client.invalidateQueries({ queryKey: keys.books });
      toast.success('Device revoked');
    },
  });

  // The list refreshes when a phone pairs (SSE `device`); close the code once it's used.
  useEffect(() => {
    if (!pairing || !devices.data) return;
    const added = devices.data.find((d) => !known.current.has(d.id));
    if (added) {
      setPairing(null);
      toast.success(`Paired ${added.name}`);
    }
  }, [devices.data, pairing]);

  const onRevoke = async (d: DeviceView) => {
    const ok = await confirm({
      title: `Revoke ${d.name}?`,
      message: (
        <p>
          The phone is disconnected from this server at once and its waiting "server + phone" requests are dropped.
          Books already on the phone stay there. To use it again, pair it again.
        </p>
      ),
      confirmLabel: 'Revoke',
      tone: 'danger',
    });
    if (ok) revoke.mutate(d.id);
  };

  return (
    <Card
      id="devices"
      title="Devices"
      description="Phones running the LibriSync app in connected mode. Each has its own access; revoke one without affecting the others."
      actions={
        !pairing && (
          <Button icon={<Smartphone size={16} />} onClick={() => create.mutate()} loading={create.isPending}>
            Pair a phone
          </Button>
        )
      }
    >
      <div className={styles.stack}>
        {pairing && (
          <PairingPanel pairing={pairing} onRenew={() => create.mutate()} renewing={create.isPending} onClose={() => setPairing(null)} />
        )}
        {devices.isPending ? (
          <SkeletonRows rows={2} label="Loading devices" />
        ) : devices.isError ? (
          <ErrorState error={devices.error} onRetry={() => void devices.refetch()} />
        ) : devices.data.length === 0 ? (
          !pairing && (
            <EmptyState icon={<Smartphone size={28} />} title="No paired phones">
              Pair a phone to browse this library from the LibriSync app and copy books onto it.
            </EmptyState>
          )
        ) : (
          <ul className={styles.devices}>
            {devices.data.map((d) => (
              <DeviceRow key={d.id} device={d} now={now} onRevoke={() => void onRevoke(d)} />
            ))}
          </ul>
        )}
      </div>
    </Card>
  );
}
