import { useEffect, useRef, useState } from 'react';
import { useMutation, useQueryClient } from '@tanstack/react-query';
import QRCode from 'qrcode';
import { RefreshCw, Smartphone, Unplug } from 'lucide-react';
import { devicesApi } from '../../api/endpoints';
import { keys, useDevices } from '../../api/queries';
import type { DeviceView, PairingCode } from '../../api/types';
import { Badge } from '../../components/Badge';
import { Button } from '../../components/Button';
import { Card } from '../../components/Card';
import { useConfirm } from '../../components/Confirm';
import { CopyButton } from '../../components/CopyButton';
import { EmptyState, ErrorState, SkeletonRows } from '../../components/Feedback';
import { toast } from '../../components/Toast';
import { useNow } from '../../hooks/useNow';
import { formatDate, formatDuration, formatRelative } from '../../lib/format';
import styles from './DevicesCard.module.css';

/** The link the LibriSync app opens (deep link or in-app QR scanner). */
export function pairingLink(serverUrl: string, code: string): string {
  return `librisync://pair?url=${encodeURIComponent(serverUrl)}&code=${encodeURIComponent(code)}`;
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
  const serverUrl = pairing.url ?? window.location.origin;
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
          </div>
          <div>
            <dt>Pairing code</dt>
            <dd>
              <code className={styles.code}>{displayCode(pairing.code)}</code>
              <CopyButton text={pairing.code} iconOnly label="Copy pairing code" />
            </dd>
          </div>
        </dl>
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
