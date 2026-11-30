import type { Settings } from '../../api/types';

/** Field path ("audible.dailyLicenceCap") → message. */
export type FieldErrors = Partial<Record<string, string>>;

const HHMM = /^([01]\d|2[0-3]):[0-5]\d$/;

function intIn(v: number, min: number, max: number): boolean {
  return Number.isInteger(v) && v >= min && v <= max;
}

/** Why an external URL won't do, or null if it's fine. Mirrors the server's check. */
export function externalUrlProblem(value: string): string | null {
  let url: URL;
  try {
    url = new URL(value.trim());
  } catch {
    return 'Enter a full address, e.g. https://example.com/librisync.';
  }
  if (url.protocol !== 'http:' && url.protocol !== 'https:') return 'Use an http:// or https:// address.';
  if (url.username || url.password) return 'Leave out the user name and password.';
  if (url.search || url.hash) return 'Leave out the ?query and #fragment.';
  return null;
}

/** Client-side checks for the ranges API.md documents. The server validates again. */
export function validateSettings(s: Settings): FieldErrors {
  const e: FieldErrors = {};

  if (!s.general.instanceName.trim()) e['general.instanceName'] = 'Give this instance a name.';
  if (s.general.externalUrl !== null && !s.general.externalUrlFromEnv) {
    const problem = externalUrlProblem(s.general.externalUrl);
    if (problem) e['general.externalUrl'] = problem;
  }

  if (!s.media.folderTemplate.trim()) e['media.folderTemplate'] = 'The template cannot be empty.';
  else if (!s.media.folderTemplate.includes('{title}'))
    e['media.folderTemplate'] = 'Include {title}, or every book in a series lands in the same folder.';
  if (!s.media.noSeriesFolderTemplate.trim()) e['media.noSeriesFolderTemplate'] = 'The template cannot be empty.';
  else if (!s.media.noSeriesFolderTemplate.includes('{title}'))
    e['media.noSeriesFolderTemplate'] = 'Include {title}, or books by the same author share a folder.';

  if (!intIn(s.sync.intervalHours, 1, 168)) e['sync.intervalHours'] = 'A whole number of hours from 1 to 168.';

  const { windowStart, windowEnd } = s.backfill;
  if ((windowStart === null) !== (windowEnd === null)) e['backfill.windowEnd'] = 'Set both a start and an end time.';
  if (windowStart !== null && !HHMM.test(windowStart)) e['backfill.windowStart'] = 'Use HH:MM.';
  if (windowEnd !== null && !HHMM.test(windowEnd)) e['backfill.windowEnd'] = 'Use HH:MM.';
  if (windowStart !== null && windowStart === windowEnd) e['backfill.windowEnd'] = 'Start and end cannot be the same.';

  if (!intIn(s.audible.dailyLicenceCap, 1, 200)) e['audible.dailyLicenceCap'] = 'A whole number from 1 to 200.';
  if (!intIn(s.audible.spacingMinMinutes, 0, 1440)) e['audible.spacingMinMinutes'] = 'Minutes, 0 or more.';
  if (!intIn(s.audible.spacingMaxMinutes, 0, 1440)) e['audible.spacingMaxMinutes'] = 'Minutes, 0 or more.';
  else if (s.audible.spacingMaxMinutes < s.audible.spacingMinMinutes)
    e['audible.spacingMaxMinutes'] = 'Must be at least the minimum.';
  if (!intIn(s.audible.throttleCooldownHours, 1, 168))
    e['audible.throttleCooldownHours'] = 'A whole number of hours from 1 to 168.';

  if (!intIn(s.downloads.concurrency, 1, 4)) e['downloads.concurrency'] = 'From 1 to 4.';

  return e;
}
