/**
 * Settings → "LibriSync Server". Only rendered when the build has server mode
 * (`isServerModeEnabled()`); SettingsScreen does the gating.
 */
import React, { useState } from 'react';
import { View, Text, TouchableOpacity, Alert } from 'react-native';
import { Ionicons } from '@expo/vector-icons';
import Button from '../Button';
import { useStyles } from '../../hooks/useStyles';
import type { Theme } from '../../hooks/useStyles';
import { useTheme } from '../../styles/theme';
import { useServer } from '../../services/server/ServerContext';
import { disconnect } from '../../services/server/connection';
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
  const { connected, connection, status, health, refresh } = useServer();
  const [busy, setBusy] = useState(false);
  const [refreshing, setRefreshing] = useState(false);

  const healthTone = (type: HealthItem['type']) =>
    type === 'error' ? colors.error : type === 'warning' ? colors.warning : colors.info;

  const onRefresh = async () => {
    setRefreshing(true);
    try {
      await refresh();
    } finally {
      setRefreshing(false);
    }
  };

  const onDisconnect = () => {
    const name = serverLabel(connection);
    Alert.alert(
      `Disconnect from ${name}?`,
      'This phone goes back to working on its own. Store accounts you moved to the server '
        + 'resume syncing and downloading on this phone. Books already on this phone stay.\n\n'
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
              await refresh();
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

  if (!connected || !connection) {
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

  return (
    <View style={styles.section}>
      <Text style={styles.sectionTitle}>LibriSync Server</Text>

      <View style={styles.card}>
        <View style={styles.row}>
          <Ionicons name="server" size={20} color={status ? colors.success : colors.warning} />
          <Text style={styles.cardValue} numberOfLines={1}>{serverLabel(connection)}</Text>
        </View>
        <Text style={styles.mono} selectable numberOfLines={1}>{connection.url}</Text>
        {!!version && <Text style={styles.cardDescription}>Version {version}</Text>}
        <Text style={styles.cardDescription}>This phone: {connection.deviceName}</Text>
      </View>

      <View style={styles.card}>
        <Text style={styles.cardLabel}>Status</Text>
        {status ? (
          <Text style={styles.cardValue}>
            {`${status.books} books · ${status.downloaded} downloaded · ${status.queued} queued`}
          </Text>
        ) : (
          <Text style={[styles.cardValue, { color: colors.warning }]}>
            Can't reach {serverLabel(connection)}
          </Text>
        )}
        {issues.length === 0 && !!status && (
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
