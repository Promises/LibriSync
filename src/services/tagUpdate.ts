/**
 * Settings → Storage → Update Tags: write the identity tags (which store a book is from,
 * and its ids) into books downloaded before they existed, so the folder scan can
 * recognise them by their tags. Android only; see `TagUpdater.kt`.
 */
import { Platform } from 'react-native';
import { getLastTagUpdate, initializeDatabase, updateDownloadTags } from '../../modules/expo-rust-bridge';
import type { TagUpdateSummary } from '../../modules/expo-rust-bridge';
import { getDatabasePath } from '../utils/appPaths';

export async function runTagUpdate(): Promise<TagUpdateSummary> {
  const dbPath = getDatabasePath();
  initializeDatabase(dbPath);
  return updateDownloadTags(dbPath);
}

export function loadLastTagUpdate(): TagUpdateSummary | null {
  if (Platform.OS !== 'android') return null;
  try {
    return getLastTagUpdate();
  } catch (error) {
    console.warn('[tags] Could not read the last tag update:', error);
    return null;
  }
}

const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

/** "3 updated · 55 already current · 1 MP3 left as is", for the Settings row. */
export function summarizeTagUpdate(s: TagUpdateSummary): string {
  const parts = [`${s.updated} updated`];
  if (s.current) parts.push(`${s.current} already current`);
  if (s.skipped) parts.push(`${s.skipped} left as is`);
  if (s.unavailable) parts.push(`${s.unavailable} not found`);
  if (s.failed) parts.push(`${s.failed} failed`);
  return parts.join(' · ');
}

/** The alert after a run. */
export function describeTagUpdate(s: TagUpdateSummary): string {
  const lines = [`Checked ${plural(s.books, 'downloaded book', 'downloaded books')}.`];
  lines.push(`• ${plural(s.updated, 'book', 'books')} updated`);
  if (s.current) lines.push(`• ${plural(s.current, 'book', 'books')} already up to date`);
  if (s.skipped) lines.push(`• ${plural(s.skipped, 'book', 'books')} left as is (MP3 files aren't updated)`);
  if (s.unavailable) lines.push(`• ${plural(s.unavailable, 'file', 'files')} not found; run Scan to check the folder`);
  if (s.failed) lines.push(`• ${plural(s.failed, 'file', 'files')} couldn't be updated and were left unchanged`);
  return lines.join('\n');
}
