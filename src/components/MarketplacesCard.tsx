/**
 * Which Audible marketplaces one account's library sync reads — the phone's version of
 * Libation 14's Marketplaces dialog (LibationUiBase/MarketplacesUi.cs).
 *
 * Audible keeps a separate library per marketplace, and one sign-in works in all of
 * them, so titles bought while the Amazon address pointed at another country are only
 * missing because nothing looks there. Checking is done on request only: one library
 * request per marketplace, in sequence.
 */
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { View, Text, TouchableOpacity, Alert } from 'react-native';
import { Ionicons } from '@expo/vector-icons';
import Button from './Button';
import { useStyles } from '../hooks/useStyles';
import { useTheme } from '../styles/theme';
import type { Theme } from '../hooks/useStyles';
import {
  RustBridgeError,
  getSupportedLocales,
  probeMarketplaces,
  setAccountMarketplaces,
} from '../../modules/expo-rust-bridge';
import type { Account, MarketplaceProbeResult } from '../../modules/expo-rust-bridge';
import { getDatabasePath } from '../utils/appPaths';
import { getAdditionalMarketplaces, getLocaleCode } from '../services/providers/audible';

interface Props {
  account: Account;
  /** Called with the stored account after its marketplaces change. */
  onAccountUpdated: (account: Account) => void;
}

const INTRO =
  'Audible keeps a separate library for each marketplace. A title bought while your Amazon ' +
  "address was set to another country stays in that country's library, and LibriSync only " +
  'syncs the marketplaces ticked here. No second sign-in is needed: this account works in ' +
  'every marketplace.';
const CHECK_BUTTON = 'Check other marketplaces';
const CHECKING = 'Checking marketplaces...';
const NONE_FOUND = 'No other marketplace holds titles for this account.';
const NONE_CHECKED =
  "No marketplace could be checked. Sync this account's library to refresh its sign-in, then try again.";
const THROTTLED =
  'Audible is limiting requests from this account right now, so marketplaces cannot be checked. ' +
  'Try again in an hour.';
const HOME_FALLBACK = 'Home marketplace';
const UNTICK_WARNING =
  "Unticking a marketplace makes its books unavailable after this account's next full sync.";

/** One line of the list: a marketplace, what is known about it, and whether it can be ticked. */
interface Row {
  code: string;
  text: string;
  canTick: boolean;
  isHome: boolean;
}

function plural(count: number, one: string, many: string): string {
  return count === 1 ? one : many;
}

/** One probed marketplace, as a line in the list (upstream `MarketplacesUi.ResultText`). */
function resultText(result: MarketplaceProbeResult): string {
  const name = result.name || result.country_code.toUpperCase();
  const count = result.title_count;
  switch (result.outcome) {
    case 'already_scanned':
      return `${name} — already synced by this account`;
    case 'scanned_by_another_account':
      return `${name} — already synced by ${result.claimed_by ?? 'another account'}`;
    case 'titles_found':
      return count == null
        ? `${name} — has titles`
        : `${name} — ${count} ${plural(count, 'title', 'titles')}`;
    case 'empty':
      return count === 0 ? `${name} — no titles` : `${name} — reachable, title count unknown`;
    default:
      return `${name} — could not be checked (${result.error ?? 'unknown error'})`;
  }
}

/**
 * What a check turned up (upstream `MarketplacesUi.Summary`). A marketplace that could
 * not be reached says nothing about what is in it, so failures are never folded into
 * "nothing found".
 */
function summary(results: MarketplaceProbeResult[]): string {
  const found = results.filter((r) => r.outcome === 'titles_found');
  const failed = results.filter((r) => r.outcome === 'failed').length;
  const answered = results.filter((r) => r.outcome === 'titles_found' || r.outcome === 'empty').length;

  const unknown = failed === 0
    ? ''
    : `\n\n${failed} ${plural(failed, 'marketplace', 'marketplaces')} could not be checked, so what ${plural(failed, 'it holds', 'they hold')} is unknown.`;

  if (found.length === 0) {
    return answered === 0 ? NONE_CHECKED : NONE_FOUND + unknown;
  }

  const list = found
    .map((r) => (r.title_count == null ? r.name : `${r.name} (${r.title_count})`))
    .join(', ');
  const lead = found.length === 1
    ? `Found titles in another marketplace: ${list}.\n\nTick it and save to include it in library syncs.`
    : `Found titles in ${found.length} other marketplaces: ${list}.\n\nTick the ones to include in library syncs, then save.`;
  return lead + unknown;
}

function sameCodes(a: string[], b: Set<string>): boolean {
  return a.length === b.size && a.every((code) => b.has(code));
}

export default function MarketplacesCard({ account, onAccountUpdated }: Props) {
  const styles = useStyles(createStyles);
  const { colors } = useTheme();

  const homeCode = getLocaleCode(account).toLowerCase();
  const savedExtras = useMemo(() => getAdditionalMarketplaces(account), [account]);

  const [ticked, setTicked] = useState<Set<string>>(() => new Set(savedExtras));
  const [results, setResults] = useState<MarketplaceProbeResult[] | null>(null);
  const [status, setStatus] = useState<string | null>(null);
  const [checking, setChecking] = useState(false);
  const [saving, setSaving] = useState(false);

  // The account a check's answer belongs to. A check is one request per marketplace and
  // can outlive a switch to another account; its answer must not land on that one.
  const accountIdRef = useRef(account.account_id);
  accountIdRef.current = account.account_id;

  // A different account, or its stored list changed: start again from what is saved.
  // Keyed on the codes, not the object, so a token refresh doesn't wipe a check's results.
  const savedKey = savedExtras.join(',');
  useEffect(() => {
    setTicked(new Set(savedKey ? savedKey.split(',') : []));
    setResults(null);
    setStatus(null);
  }, [account.account_id, savedKey]);

  const localeNames = useMemo(() => {
    const names = new Map<string, string>();
    try {
      for (const locale of getSupportedLocales()) {
        names.set(locale.country_code.toLowerCase(), locale.name);
      }
    } catch (error) {
      console.warn('[MarketplacesCard] Could not read the marketplace list:', error);
    }
    return names;
  }, []);

  const nameOf = useCallback(
    (code: string) => localeNames.get(code) ?? code.toUpperCase(),
    [localeNames],
  );

  const rows: Row[] = useMemo(() => {
    const homeRow: Row = {
      code: homeCode,
      text: `${account.locale?.name || (homeCode ? nameOf(homeCode) : HOME_FALLBACK)} — this account's own marketplace`,
      canTick: false,
      isHome: true,
    };

    if (!results) {
      // Before a check, only what the account already syncs: enough to untick one.
      return [
        homeRow,
        ...savedExtras.map((code) => ({ code, text: nameOf(code), canTick: true, isHome: false })),
      ];
    }

    const list: Row[] = results.map((result) => {
      const code = result.country_code.toLowerCase();
      if (code === homeCode) return homeRow;
      const isSaved = savedExtras.includes(code);
      return {
        code,
        text: resultText(result),
        // A marketplace another account syncs must not be ticked here (it would be
        // imported twice), and one that failed says nothing about what is there. One
        // this account already syncs stays tickable so it can be removed.
        canTick: isSaved
          || result.outcome === 'titles_found'
          || result.outcome === 'empty',
        isHome: false,
      };
    });
    return list.some((row) => row.isHome) ? list : [homeRow, ...list];
  }, [results, savedExtras, homeCode, account.locale?.name, nameOf]);

  const dirty = !sameCodes(savedExtras, ticked);
  const removing = savedExtras.filter((code) => !ticked.has(code));

  const toggle = (code: string) => {
    setTicked((current) => {
      const next = new Set(current);
      if (next.has(code)) next.delete(code);
      else next.add(code);
      return next;
    });
  };

  const handleCheck = async () => {
    const checkedAccountId = account.account_id;
    const isStale = () => accountIdRef.current !== checkedAccountId;
    setChecking(true);
    setStatus(CHECKING);
    try {
      const probed = await probeMarketplaces(getDatabasePath(), checkedAccountId);
      if (isStale()) return;
      setResults(probed);
      // Marketplaces holding titles start ticked, as upstream does; nothing is saved
      // until the user presses Save.
      setTicked((current) => {
        const next = new Set(current);
        for (const result of probed) {
          if (result.outcome === 'titles_found') next.add(result.country_code.toLowerCase());
        }
        return next;
      });
      setStatus(summary(probed));
    } catch (error) {
      if (isStale()) return;
      // Retrying stays possible: the native side refuses during the cooldown anyway,
      // and a permanently disabled button would outlast it.
      if (error instanceof RustBridgeError && error.code === 'license_throttled') {
        setStatus(THROTTLED);
      } else {
        console.warn('[MarketplacesCard] Marketplace check failed:', error);
        const message = (error as any)?.message ?? String(error);
        setStatus(`${NONE_CHECKED}\n\n(${message})`);
      }
    } finally {
      setChecking(false);
    }
  };

  const save = async () => {
    setSaving(true);
    try {
      const dbPath = getDatabasePath();
      // Keep the stored order (home first, then as added), then anything newly ticked.
      const codes = [
        ...savedExtras.filter((code) => ticked.has(code)),
        ...rows.filter((row) => !row.isHome && ticked.has(row.code) && !savedExtras.includes(row.code))
          .map((row) => row.code),
      ];
      // Rust's canonical list (home, unknown codes and duplicates dropped) is what
      // the account now holds; no re-read needed.
      const stored = await setAccountMarketplaces(dbPath, account.account_id, codes);
      onAccountUpdated({ ...account, additional_marketplaces: stored });
      Alert.alert(
        'Marketplaces Saved',
        stored.length > 0
          ? 'The next library sync reads every ticked marketplace.'
          : "The next library sync reads only this account's own marketplace.",
      );
    } catch (error) {
      const message = error instanceof RustBridgeError && error.code === 'marketplace_claimed'
        ? `${(error as Error).message}\n\nAnother account for this sign-in already syncs that marketplace.`
        : (error as any)?.message ?? String(error);
      Alert.alert('Could Not Save Marketplaces', message);
    } finally {
      setSaving(false);
    }
  };

  const handleSave = () => {
    if (removing.length === 0) {
      void save();
      return;
    }
    Alert.alert(
      'Stop Syncing Marketplace?',
      `${removing.map(nameOf).join(', ')}: ${UNTICK_WARNING}`,
      [
        { text: 'Cancel', style: 'cancel' },
        { text: 'Save', style: 'destructive', onPress: () => void save() },
      ],
    );
  };

  return (
    <View style={styles.card}>
      <Text style={styles.label}>
        {savedExtras.length > 0 ? `Marketplaces (${savedExtras.length + 1})` : 'Marketplaces'}
      </Text>
      <Text style={styles.body}>{INTRO}</Text>

      <View style={styles.list}>
        {rows.map((row) => {
          const isTicked = row.isHome || ticked.has(row.code);
          const iconColor = !row.canTick
            ? colors.textTertiary
            : isTicked ? colors.accent : colors.textSecondary;
          return (
            <TouchableOpacity
              key={row.code}
              style={styles.row}
              onPress={() => toggle(row.code)}
              disabled={!row.canTick || saving}
              accessibilityRole="checkbox"
              accessibilityState={{ checked: isTicked, disabled: !row.canTick }}
            >
              <Ionicons
                name={isTicked ? 'checkbox' : 'square-outline'}
                size={20}
                color={iconColor}
              />
              <Text style={row.canTick || row.isHome ? styles.rowText : styles.rowTextMuted}>
                {row.text}
              </Text>
            </TouchableOpacity>
          );
        })}
      </View>

      {!!status && <Text style={styles.status}>{status}</Text>}
      {savedExtras.length > 0 && (
        <Text style={styles.warning}>{UNTICK_WARNING}</Text>
      )}

      <View style={styles.actions}>
        <Button
          title={CHECK_BUTTON}
          onPress={handleCheck}
          variant="outlined"
          state="primary"
          loading={checking}
          disabled={checking || saving}
          style={styles.action}
        />
        {dirty && (
          <Button
            title="Save"
            onPress={handleSave}
            variant="filled"
            state="primary"
            loading={saving}
            disabled={checking || saving}
            style={styles.action}
          />
        )}
      </View>
    </View>
  );
}

const createStyles = (theme: Theme) => ({
  card: {
    backgroundColor: theme.colors.backgroundSecondary,
    padding: theme.spacing.md,
    borderRadius: 8,
    marginBottom: theme.spacing.sm,
    borderWidth: 1,
    borderColor: theme.colors.border,
  },
  label: {
    ...theme.typography.caption,
    marginBottom: theme.spacing.xs,
    textTransform: 'uppercase' as const,
  },
  body: {
    ...theme.typography.caption,
  },
  list: {
    marginTop: theme.spacing.sm,
  },
  row: {
    flexDirection: 'row' as const,
    alignItems: 'center' as const,
    paddingVertical: theme.spacing.xs,
  },
  rowText: {
    ...theme.typography.body,
    flex: 1,
    marginLeft: theme.spacing.sm,
  },
  rowTextMuted: {
    ...theme.typography.body,
    flex: 1,
    marginLeft: theme.spacing.sm,
    color: theme.colors.textTertiary,
  },
  status: {
    ...theme.typography.caption,
    marginTop: theme.spacing.sm,
  },
  warning: {
    ...theme.typography.caption,
    marginTop: theme.spacing.sm,
    color: theme.colors.warning,
  },
  actions: {
    marginTop: theme.spacing.sm,
  },
  action: {
    marginTop: theme.spacing.sm,
  },
});
