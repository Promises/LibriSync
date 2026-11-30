/**
 * Presentation helpers shared by the connected-mode screens: how server and phone
 * states are labelled and coloured, error text and dates.
 */
import { useCallback, useEffect, useRef, useState } from 'react';
import { Alert } from 'react-native';
import type { ColorScheme } from '../../styles/theme';
import { ServerApiError, type ServerClient } from '../../services/server/client';
import { useServer } from '../../services/server/ServerContext';
import { ServerActionError } from '../../services/server/actions';
import type { ServerConnection } from '../../services/server/connection';
import type { PhoneState } from '../../services/server/phoneState';
import type { BookStatus } from '../../services/server/types';

type Tone = keyof Pick<
  ColorScheme,
  'success' | 'info' | 'accent' | 'warning' | 'error' | 'textSecondary'
>;

export type StateMeta = { label: string; tone: Tone; icon: string };

export const BOOK_STATUS_META: Record<BookStatus, StateMeta> = {
  downloaded: { label: 'On server', tone: 'success', icon: 'server' },
  queued: { label: 'Queued on server', tone: 'info', icon: 'time-outline' },
  downloading: { label: 'Server downloading', tone: 'accent', icon: 'cloud-download-outline' },
  wanted: { label: 'Not on server', tone: 'textSecondary', icon: 'cloud-outline' },
  excluded: { label: 'Plus title', tone: 'textSecondary', icon: 'remove-circle-outline' },
  cooldown: { label: 'Cooldown', tone: 'warning', icon: 'snow-outline' },
  failed: { label: 'Server failed', tone: 'error', icon: 'alert-circle-outline' },
  skipped: { label: 'Skipped', tone: 'textSecondary', icon: 'ban-outline' },
};

export const PHONE_STATE_META: Record<PhoneState, StateMeta> = {
  on_phone: { label: 'On phone', tone: 'success', icon: 'phone-portrait' },
  downloading: { label: 'Downloading to phone', tone: 'accent', icon: 'download-outline' },
  waiting_for_server: { label: 'Waiting for server', tone: 'info', icon: 'hourglass-outline' },
  not_on_phone: { label: 'Not on phone', tone: 'textSecondary', icon: 'phone-portrait-outline' },
};

/** The server statuses a book can be filtered by, in the order the filter lists them. */
export const FILTERABLE_STATUSES: BookStatus[] = [
  'downloaded', 'queued', 'downloading', 'wanted', 'failed', 'cooldown', 'excluded', 'skipped',
];

/** Statuses a server is still working through — worth polling while visible. */
export const IN_FLIGHT_STATUSES: BookStatus[] = ['queued', 'downloading'];

export function isServerApiError(e: unknown): e is ServerApiError {
  return e instanceof ServerApiError;
}

/**
 * What went wrong, in words the user can act on. Phone-side preconditions
 * (`ServerActionError`) say where to fix them; a revoked token says to pair again.
 */
export function errorText(e: unknown): string {
  if (e instanceof ServerActionError) {
    switch (e.code) {
      case 'no_download_directory':
        return 'Choose a download folder first: Settings → Storage → Download Directory.';
      case 'notification_permission':
        return 'LibriSync needs permission to show notifications to download in the background. '
          + 'Allow notifications for LibriSync in the system settings, then try again.';
      case 'not_connected':
        return 'This phone is not connected to a LibriSync Server any more. Connect again in Settings.';
    }
  }
  if (e instanceof ServerApiError && e.isAuthError) {
    return 'The server no longer accepts this phone (it was removed under Settings → Devices). '
      + 'Disconnect in Settings and pair again.';
  }
  if (e instanceof Error && e.message) return e.message;
  return String(e ?? 'Unknown error');
}

export function hostOf(url: string): string {
  const match = /^[a-z][a-z0-9+.-]*:\/\/([^/?#]+)/i.exec(url.trim());
  return match ? match[1] : url;
}

/** How the UI names the server: its host. */
export function serverLabel(connection: Pick<ServerConnection, 'serverUrl'> | null): string {
  return connection ? hostOf(connection.serverUrl) : 'the server';
}

export function formatLength(minutes: number): string {
  if (!minutes || minutes <= 0) return '';
  const h = Math.floor(minutes / 60);
  const m = Math.round(minutes % 60);
  return h > 0 ? `${h}h ${m}m` : `${m}m`;
}

export function formatDateTime(iso: string | null): string {
  if (!iso) return '';
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? iso : d.toLocaleString();
}

export function formatDate(iso: string | null): string {
  if (!iso) return '';
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? iso : d.toLocaleDateString();
}

/** "3 min ago", "in 2 h", "just now". */
export function formatRelative(iso: string | null, now: number): string {
  if (!iso) return '';
  const t = new Date(iso).getTime();
  if (Number.isNaN(t)) return iso;
  const diff = Math.round((t - now) / 1000);
  const abs = Math.abs(diff);
  if (abs < 45) return 'just now';
  const [value, unit] =
    abs < 3600 ? [Math.round(abs / 60), 'min']
      : abs < 86400 ? [Math.round(abs / 3600), 'h']
        : [Math.round(abs / 86400), abs < 172800 ? 'day' : 'days'];
  return diff < 0 ? `${value} ${unit} ago` : `in ${value} ${unit}`;
}

/** Remaining time: "1h 05m", "4:32". */
export function formatCountdown(seconds: number): string {
  const s = Math.max(0, Math.floor(seconds));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const sec = s % 60;
  if (h > 0) return `${h}h ${String(m).padStart(2, '0')}m`;
  return `${m}:${String(sec).padStart(2, '0')}`;
}

/** A clock that re-renders its caller every `intervalMs`. */
export function useNow(intervalMs = 1000): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), intervalMs);
    return () => clearInterval(timer);
  }, [intervalMs]);
  return now;
}

/**
 * The web UI's "Download anyway?" confirmation, word for word, for a book whose
 * Audible account is in a licence cooldown. Resolves true when the user forces it.
 */
export function confirmForceDownload(context: string | null): Promise<boolean> {
  const message = [
    context,
    'Audible refused a recent licence request for this account and LibriSync is pausing '
      + 'licence requests to let the throttle clear.',
    'A forced download skips the cooldown and the daily licence limit, and is requested '
      + 'straight away. Requesting another licence now is believed to extend the throttle. '
      + 'Only do this if you need this book urgently.',
  ].filter(Boolean).join('\n\n');

  return new Promise((resolve) => {
    Alert.alert('Download anyway?', message, [
      { text: 'Cancel', style: 'cancel', onPress: () => resolve(false) },
      { text: 'Download anyway', style: 'destructive', onPress: () => resolve(true) },
    ], { cancelable: true, onDismiss: () => resolve(false) });
  });
}

/**
 * The connected server's client, read at call time — a stable function, so callbacks
 * and effects can use it without re-subscribing. Throws `not_connected` in standalone.
 */
export function useServerClient(): () => ServerClient {
  const { client } = useServer();
  const ref = useRef(client);
  ref.current = client;
  return useCallback(() => {
    if (!ref.current) {
      throw new ServerActionError('not_connected', 'Not connected to a LibriSync Server.');
    }
    return ref.current;
  }, []);
}
