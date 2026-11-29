/**
 * Settings → "LibriSync Server". Only rendered when the build has server mode
 * (`isServerModeEnabled()`); SettingsScreen does the gating.
 */
import React, { useCallback, useEffect, useState } from 'react';
import { View, Text, TouchableOpacity, Alert } from 'react-native';
import { Ionicons } from '@expo/vector-icons';
import Button from '../Button';
import Banner from './Banner';
import { useStyles } from '../../hooks/useStyles';
import type { Theme } from '../../hooks/useStyles';
import { useTheme } from '../../styles/theme';
import { useServer } from '../../services/server/ServerContext';
import { clearMovedAccounts } from '../../services/server/movedAccounts';
import type { HealthItem } from '../../services/server/types';
import { errorText, serverLabel } from './serverUi';

const HEALTH_ICON: Record<HealthItem['type'], keyof typeof Ionicons.glyphMap> = {
  ok: 'checkmark-circle',
  notice: 'information-circle',
  warning: 'warning',
  error: 'alert-circle',
};

export default function ServerSettingsSection({ navigation }: { navigation: any }) {
  const styles = useStyles(createStyles);
  const { colors } = useTheme();
  const { connection, client, status, health, reachable, revoked, lastError, disconnect, refreshStatus } = useServer();
  const [busy, setBusy] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const [licenceWait, setLicenceWait] = useState<string | null>(null);

  /**
   * The next licence slot is only known from the queue: a waiting item says
   * "Licence budget: next slot 14:20". Nothing shown when no item is waiting on it.
   */
  const loadLicenceWait = useCallback(async () => {
    if (!client) return;
    try {
      const queue = await client.queue();
      setLicenceWait(queue.find((item) => /licen[cs]e/i.test(item.waitingReason ?? ''))?.waitingReason ?? null);
    } catch {
      setLicenceWait(null);
    }
  }, [client]);

  useEffect(() => {
    loadLicenceWait();
  }, [loadLicenceWait, status]);

  const healthTone = (type: HealthItem['type']) =>
    type === 'error' ? colors.error : type === 'warning' ? colors.warning : colors.info;

  const onRefresh = async () => {
    setRefreshing(true);
    try {
      await Promise.all([refreshStatus(), loadLicenceWait()]);
    } finally {
      setRefreshing(false);
    }
  };

  const onDisconnect = () => {
    const name = serverLabel(connection);
    Alert.alert(
      `Disconnect from ${name}?`,
      'This phone goes back to working on its own: its store accounts resume syncing and '
        + 'downloading here. Books already on this phone stay.\n\n'
        + 'The server keeps its accounts and books. To connect again, pair this phone again.',
      [
        { text: 'Cancel', style: 'cancel' },
        {
          text: 'Disconnect',
          style: 'destructive',
          onPress: async () => {
            setBusy(true);
            try {
              await disconnect();
              await clearMovedAccounts();
            } catch (e) {
              Alert.alert('Disconnect failed', errorText(e));
            } finally {
              setBusy(false);
            }
          },
        },
      ],
    );
  };

  if (!connection) {
    return (
      <View style={styles.section}>
        <Text style={styles.sectionTitle}>LibriSync Server</Text>
        <TouchableOpacity
          style={styles.settingItem}
          onPress={() => navigation.navigate('ConnectServer')}
          accessibilityRole="button"
        >
          <Ionicons name="server-outline" size={24} color={colors.accent} style={styles.leadingIcon} />
          <View style={styles.settingInfo}>
            <Text style={styles.settingLabel}>Connect to LibriSync Server</Text>
            <Text style={styles.settingDescription}>
              Let your own server keep the store accounts and download the books; this phone
              browses its library and pulls books onto the phone.
            </Text>
          </View>
          <Ionicons name="chevron-forward" size={20} color={colors.textSecondary} />
        </TouchableOpacity>
      </View>
    );
  }

  const issues = health.filter((item) => item.type !== 'ok');
  const version = status?.version ?? connection.serverVersion;
  const unreachable = reachable === false;

  return (
    <View style={styles.section}>
      <Text style={styles.sectionTitle}>LibriSync Server</Text>

      {revoked && (
        <Banner tone="error" title="This phone was removed from the server">
          The server no longer accepts this phone's token (it was revoked under Settings →
          Devices). Disconnect, then pair again.
        </Banner>
      )}

      <View style={styles.card}>
        <View style={styles.row}>
          <Ionicons
            name="server"
            size={20}
            color={revoked ? colors.error : unreachable ? colors.warning : colors.success}
          />
          <Text style={styles.cardValue} numberOfLines={1}>{serverLabel(connection)}</Text>
        </View>
        <Text style={styles.mono} selectable numberOfLines={1}>{connection.serverUrl}</Text>
        {!!version && <Text style={styles.cardDescription}>Version {version}</Text>}
        <Text style={styles.cardDescription}>This phone: {connection.deviceName}</Text>
      </View>

      <View style={styles.card}>
        <Text style={styles.cardLabel}>Status</Text>
        {unreachable ? (
          <>
            <Text style={[styles.cardValue, { color: colors.warning }]}>
              Can't reach {serverLabel(connection)}
            </Text>
            {!!lastError && <Text style={styles.cardDescription}>{lastError.message}</Text>}
          </>
        ) : status ? (
          <Text style={styles.cardValue}>
            {`${status.books} books · ${status.downloaded} downloaded · ${status.queued} queued`}
          </Text>
        ) : (
          <Text style={styles.cardDescription}>Checking…</Text>
        )}
        {!!licenceWait && <Text style={styles.cardDescription}>{licenceWait}</Text>}
        {issues.length === 0 && !!status && !unreachable && (
          <Text style={styles.cardDescription}>No health issues.</Text>
        )}
        {issues.map((item) => (
          <View key={`${item.source}:${item.message}`} style={styles.healthRow}>
            <Ionicons name={HEALTH_ICON[item.type]} size={16} color={healthTone(item.type)} />
            <Text style={styles.healthText}>{item.message}</Text>
          </View>
        ))}
        <TouchableOpacity onPress={onRefresh} disabled={refreshing} style={styles.refresh}>
          <Text style={styles.link}>{refreshing ? 'Refreshing…' : 'Refresh'}</Text>
        </TouchableOpacity>
      </View>

      <Button
        title="Disconnect"
        onPress={onDisconnect}
        variant="outlined"
        state="error"
        loading={busy}
      />
    </View>
  );
}

const createStyles = (theme: Theme) => ({
  section: { marginBottom: theme.spacing.xl },
  sectionTitle: { ...theme.typography.subtitle, marginBottom: theme.spacing.md },
  settingItem: {
    flexDirection: 'row' as const,
    alignItems: 'center' as const,
    backgroundColor: theme.colors.backgroundSecondary,
    padding: theme.spacing.md,
    borderRadius: 8,
    marginBottom: theme.spacing.sm,
    borderWidth: 1,
    borderColor: theme.colors.border,
  },
  leadingIcon: { marginRight: theme.spacing.md },
  settingInfo: { flex: 1, marginRight: theme.spacing.md },
  settingLabel: { ...theme.typography.body, fontWeight: '600' as const, marginBottom: theme.spacing.xs },
  settingDescription: { ...theme.typography.caption },
  card: {
    backgroundColor: theme.colors.backgroundSecondary,
    padding: theme.spacing.md,
    borderRadius: 8,
    marginBottom: theme.spacing.sm,
    borderWidth: 1,
    borderColor: theme.colors.border,
    gap: theme.spacing.xs,
  },
  row: { flexDirection: 'row' as const, alignItems: 'center' as const, gap: theme.spacing.sm },
  cardLabel: { ...theme.typography.caption, textTransform: 'uppercase' as const },
  cardValue: { ...theme.typography.body, fontWeight: '600' as const, flexShrink: 1 },
  cardDescription: { ...theme.typography.caption },
  mono: { ...theme.typography.caption, fontFamily: theme.typography.mono.fontFamily },
  healthRow: {
    flexDirection: 'row' as const,
    alignItems: 'flex-start' as const,
    gap: theme.spacing.sm,
    marginTop: theme.spacing.xs,
  },
  healthText: { ...theme.typography.caption, flex: 1, color: theme.colors.textPrimary },
  refresh: { alignSelf: 'flex-start' as const, paddingVertical: theme.spacing.xs },
  link: { ...theme.typography.caption, color: theme.colors.link },
});
