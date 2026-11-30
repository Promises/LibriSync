/**
 * One store account on the server (`AccountView`): state, counts, licence usage,
 * cooldown, the three per-account switches, Sync now and Remove.
 */
import React, { useState } from 'react';
import { View, Text, Switch, Alert, ActivityIndicator } from 'react-native';
import Button from '../Button';
import Banner from './Banner';
import { useStyles } from '../../hooks/useStyles';
import type { Theme } from '../../hooks/useStyles';
import { useTheme } from '../../styles/theme';
import { sourceDisplay } from '../../services/providers/registry';
import type { AccountPatch, AccountView, ProviderInfo } from '../../services/server/types';
import { errorText, formatCountdown, formatDateTime, formatRelative, useServerClient } from './serverUi';

interface Props {
  account: AccountView;
  provider: ProviderInfo | undefined;
  now: number;
  onChanged: (account: AccountView) => void;
  onRemoved: (id: string) => void;
  onSyncStarted: (id: string) => void;
  onReauth: (account: AccountView) => void;
}

export default function ServerAccountCard({
  account,
  provider,
  now,
  onChanged,
  onRemoved,
  onSyncStarted,
  onReauth,
}: Props) {
  const api = useServerClient();
  const styles = useStyles(createStyles);
  const { colors } = useTheme();
  const entry = sourceDisplay(account.provider);
  const [patching, setPatching] = useState<keyof AccountPatch | null>(null);
  const [syncing, setSyncing] = useState(false);
  const [removing, setRemoving] = useState(false);
  const [clearing, setClearing] = useState(false);

  const localeName = account.locale
    ? provider?.locales.find((l) => l.code === account.locale)?.name ?? account.locale.toUpperCase()
    : null;
  const cooldownMs = account.cooldownUntil ? new Date(account.cooldownUntil).getTime() - now : 0;
  const coolingDown = cooldownMs > 0;
  const isAudible = account.provider === 'audible';
  const result = account.lastSyncResult;

  const patch = async (key: keyof AccountPatch, value: boolean) => {
    setPatching(key);
    try {
      onChanged(await api().updateAccount(account.id, { [key]: value }));
    } catch (e) {
      Alert.alert('Could not update the account', errorText(e));
    } finally {
      setPatching(null);
    }
  };

  const syncNow = async () => {
    setSyncing(true);
    try {
      await api().syncAccount(account.id);
      onSyncStarted(account.id);
    } catch (e) {
      Alert.alert('Could not start the sync', errorText(e));
    } finally {
      setSyncing(false);
    }
  };

  const clearCooldown = async () => {
    setClearing(true);
    try {
      onChanged(await api().clearCooldown(account.id));
    } catch (e) {
      Alert.alert('Could not clear the cooldown', errorText(e));
    } finally {
      setClearing(false);
    }
  };

  /** The web UI's warning, word for word. */
  const confirmClearCooldown = () => {
    Alert.alert(
      'Clear the cooldown?',
      `Audible refused licences for this account${account.cooldownReason ? ` (${account.cooldownReason})` : ''}. `
        + `LibriSync is waiting ${formatCountdown(cooldownMs / 1000)} more before asking again.\n\n`
        + 'Requesting licences while Audible is throttling the account is believed to extend the '
        + 'throttle. Clear it only if you think the throttle has already lifted.',
      [
        { text: 'Cancel', style: 'cancel' },
        { text: 'Clear cooldown', style: 'destructive', onPress: clearCooldown },
      ],
    );
  };

  const remove = async (deregister: boolean) => {
    setRemoving(true);
    try {
      await api().deleteAccount(account.id, deregister);
      onRemoved(account.id);
    } catch (e) {
      Alert.alert('Could not remove the account', errorText(e));
      setRemoving(false);
    }
  };

  const confirmRemove = () => {
    const message =
      'The server stops syncing and downloading from this account. Books already downloaded '
      + 'stay in its library folder.'
      + (isAudible
        ? '\n\n"Remove and deregister" also removes the server\'s device from your Amazon account.'
        : '');
    Alert.alert(
      `Remove ${account.name}?`,
      message,
      isAudible
        ? [
            { text: 'Cancel', style: 'cancel' },
            { text: 'Remove only', onPress: () => remove(false) },
            { text: 'Remove and deregister', style: 'destructive', onPress: () => remove(true) },
          ]
        : [
            { text: 'Cancel', style: 'cancel' },
            { text: 'Remove', style: 'destructive', onPress: () => remove(false) },
          ],
    );
  };

  const badge = account.syncing
    ? { text: 'Syncing', color: colors.accent }
    : account.authStatus === 'expired'
      ? { text: 'Sign-in expired', color: colors.error }
      : !account.enabled
        ? { text: 'Paused', color: colors.textSecondary }
        : coolingDown
          ? { text: 'Cooldown', color: colors.warning }
          : null;

  const syncLine = !account.lastSync
    ? 'Not synced yet'
    : [
        `Last sync ${formatRelative(account.lastSync, now)}`,
        result
          ? result.ok
            ? result.added > 0
              ? `${result.added} new${result.updated > 0 ? `, ${result.updated} updated` : ''}`
              : 'no new books'
            : 'failed'
          : null,
      ].filter(Boolean).join(' · ');

  const toggles: { key: keyof AccountPatch; label: string; description: string; value: boolean }[] = [
    {
      key: 'enabled',
      label: 'Scheduled sync',
      description: 'Include this account when the server syncs on its schedule.',
      value: account.enabled,
    },
    {
      key: 'autoDownloadNew',
      label: 'Download new purchases',
      description: 'Books added to the account are downloaded on the server.',
      value: account.autoDownloadNew,
    },
    {
      key: 'backfill',
      label: 'Back-fill library',
      description: isAudible
        ? 'Download the rest of the library gradually, within the daily licence limit.'
        : 'Download the rest of the library gradually.',
      value: account.backfill,
    },
  ];

  return (
    <View style={styles.card}>
      <View style={styles.header}>
        <View style={styles.iconBox}>
          <entry.Icon size={24} color={colors[entry.tint]} />
        </View>
        <View style={styles.identity}>
          <Text style={styles.name} numberOfLines={1}>{account.name}</Text>
          <Text style={styles.caption}>
            {entry.name}
            {localeName ? ` · ${localeName}` : ''}
          </Text>
        </View>
        {!!badge && (
          <View style={[styles.badge, { borderColor: badge.color }]}>
            {account.syncing && <ActivityIndicator size="small" color={badge.color} />}
            <Text style={[styles.badgeText, { color: badge.color }]}>{badge.text}</Text>
          </View>
        )}
      </View>

      {account.authStatus === 'expired' && (
        <Banner
          tone="error"
          title="Sign-in expired"
          action={
            <Button title="Sign in again" onPress={() => onReauth(account)} variant="filled" state="primary" />
          }
        >
          The store no longer accepts this account's credentials. Signing in again keeps its
          settings, history and downloads.
        </Banner>
      )}

      {coolingDown && (
        <Banner
          tone="warning"
          title={`Licence cooldown: ${formatCountdown(cooldownMs / 1000)} left`}
          action={
            <Button
              title="Clear cooldown"
              onPress={confirmClearCooldown}
              variant="outlined"
              state="warning"
              loading={clearing}
            />
          }
        >
          {`Audible is throttling licence requests${account.cooldownReason ? ` (${account.cooldownReason})` : ''}. `
            + `Downloads for this account resume at ${formatDateTime(account.cooldownUntil)}. `
            + 'Syncing continues as normal.'}
        </Banner>
      )}

      {!coolingDown && !!result && !result.ok && (
        <Banner tone="error" title="Last sync failed">
          {result.message ?? 'No details were reported.'}
        </Banner>
      )}

      <View style={styles.stats}>
        <Stat label="Books" value={String(account.bookCount)} />
        <Stat label="Downloaded" value={String(account.downloadedCount)} />
        {account.dailyLicenceCap !== null && (
          <Stat
            label="Licences 24 h"
            value={`${account.licencesLast24h} / ${account.dailyLicenceCap}`}
            warn={account.licencesLast24h >= account.dailyLicenceCap}
          />
        )}
      </View>

      <Text style={styles.caption}>{syncLine}</Text>
      {!!account.nextSync && account.enabled && (
        <Text style={styles.caption}>Next sync {formatRelative(account.nextSync, now)}</Text>
      )}

      {toggles.map((toggle) => (
        <View key={toggle.key} style={styles.toggleRow}>
          <View style={styles.toggleText}>
            <Text style={styles.toggleLabel}>{toggle.label}</Text>
            <Text style={styles.caption}>{toggle.description}</Text>
          </View>
          {patching === toggle.key ? (
            <ActivityIndicator size="small" color={colors.accent} />
          ) : (
            <Switch
              value={toggle.value}
              onValueChange={(value) => patch(toggle.key, value)}
              disabled={patching !== null}
              trackColor={{ false: colors.border, true: colors.accentDim }}
              thumbColor={toggle.value ? colors.accent : colors.textSecondary}
              accessibilityLabel={toggle.label}
            />
          )}
        </View>
      ))}

      <View style={styles.actions}>
        <Button
          title={account.syncing ? 'Syncing…' : 'Sync now'}
          onPress={syncNow}
          variant="outlined"
          state="primary"
          loading={syncing}
          disabled={account.syncing || removing}
          style={styles.actionButton}
        />
        <Button
          title="Remove"
          onPress={confirmRemove}
          variant="outlined"
          state="error"
          loading={removing}
          style={styles.actionButton}
        />
      </View>
    </View>
  );
}

function Stat({ label, value, warn = false }: { label: string; value: string; warn?: boolean }) {
  const styles = useStyles(createStyles);
  const { colors } = useTheme();
  return (
    <View style={styles.stat}>
      <Text style={styles.statLabel}>{label}</Text>
      <Text style={[styles.statValue, warn && { color: colors.warning }]}>{value}</Text>
    </View>
  );
}

const createStyles = (theme: Theme) => ({
  card: {
    backgroundColor: theme.colors.backgroundSecondary,
    padding: theme.spacing.md,
    borderRadius: 8,
    marginBottom: theme.spacing.md,
    borderWidth: 1,
    borderColor: theme.colors.border,
    gap: theme.spacing.sm,
  },
  header: {
    flexDirection: 'row' as const,
    alignItems: 'center' as const,
    gap: theme.spacing.sm,
  },
  iconBox: {
    width: theme.spacing.xl + theme.spacing.sm,
    height: theme.spacing.xl + theme.spacing.sm,
    borderRadius: 8,
    backgroundColor: theme.colors.backgroundTertiary,
    justifyContent: 'center' as const,
    alignItems: 'center' as const,
  },
  identity: { flex: 1 },
  name: { ...theme.typography.body, fontWeight: '600' as const },
  caption: { ...theme.typography.caption },
  badge: {
    flexDirection: 'row' as const,
    alignItems: 'center' as const,
    gap: theme.spacing.xs,
    borderWidth: 1,
    borderRadius: 12,
    paddingHorizontal: theme.spacing.sm,
    paddingVertical: theme.spacing.xs / 2,
  },
  badgeText: { ...theme.typography.caption, fontWeight: '600' as const },
  stats: {
    flexDirection: 'row' as const,
    gap: theme.spacing.md,
    paddingVertical: theme.spacing.xs,
  },
  stat: { flex: 1 },
  statLabel: { ...theme.typography.caption, textTransform: 'uppercase' as const },
  statValue: { ...theme.typography.subtitle },
  toggleRow: {
    flexDirection: 'row' as const,
    alignItems: 'center' as const,
    gap: theme.spacing.md,
    paddingTop: theme.spacing.sm,
    borderTopWidth: 1,
    borderTopColor: theme.colors.border,
  },
  toggleText: { flex: 1 },
  toggleLabel: { ...theme.typography.body },
  actions: {
    flexDirection: 'row' as const,
    gap: theme.spacing.sm,
    marginTop: theme.spacing.xs,
  },
  actionButton: { flex: 1 },
});
