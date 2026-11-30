/**
 * Accounts tab while connected: the **server's** store accounts (`GET /accounts`),
 * not the phone's. Adding one signs the store in on the server through its own
 * flows (Audible device code / browser, Libro.fm & Chirp email + password).
 *
 * LibriVox stays phone-side, so its Browse action is kept in the header.
 */
import React, { useCallback, useEffect, useRef, useState } from 'react';
import { View, Text, ScrollView, TouchableOpacity, RefreshControl, ActivityIndicator, Alert } from 'react-native';
import { SafeAreaView } from 'react-native-safe-area-context';
import { useFocusEffect } from '@react-navigation/native';
import { Ionicons } from '@expo/vector-icons';
import Button from '../../components/Button';
import ProviderPickerSheet from '../../components/ProviderPickerSheet';
import ServerAccountCard from '../../components/server/ServerAccountCard';
import ServerOffline from '../../components/server/ServerOffline';
import ServerSignIn from '../../components/server/ServerSignIn';
import { errorText, serverLabel, useNow, useServerClient } from '../../components/server/serverUi';
import { useStyles } from '../../hooks/useStyles';
import type { Theme } from '../../hooks/useStyles';
import { useTheme } from '../../styles/theme';
import { useProviders } from '../../contexts/ProvidersContext';
import { ACCOUNT_PROVIDERS, LIBRIVOX_BROWSE } from '../../services/providers/registry';
import { useServer } from '../../services/server/ServerContext';
import type { AccountView, ProviderInfo } from '../../services/server/types';

/** While a sync runs, poll quickly so its end shows up; otherwise just keep counts fresh. */
const POLL_SYNCING_MS = 4_000;
const POLL_IDLE_MS = 30_000;

type SignIn = { provider: ProviderInfo; account?: AccountView };

export default function ServerAccountsScreen({ navigation }: any) {
  const styles = useStyles(createStyles);
  const { colors } = useTheme();
  const { providers: enabledProviders } = useProviders();
  const { connection, revoked } = useServer();
  const api = useServerClient();
  const now = useNow(1000);

  const [accounts, setAccounts] = useState<AccountView[] | null>(null);
  const [providers, setProviders] = useState<ProviderInfo[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const [showPicker, setShowPicker] = useState(false);
  const [signIn, setSignIn] = useState<SignIn | null>(null);
  const [focused, setFocused] = useState(false);
  const loading = useRef(false);

  const load = useCallback(async () => {
    if (loading.current) return;
    loading.current = true;
    try {
      const [list, providerList] = await Promise.all([
        api().listAccounts(),
        api().providers(),
      ]);
      setAccounts(list);
      setProviders(providerList);
      setError(null);
    } catch (e) {
      setError(errorText(e));
    } finally {
      loading.current = false;
    }
  }, [api]);

  useFocusEffect(
    useCallback(() => {
      setFocused(true);
      load();
      return () => setFocused(false);
    }, [load]),
  );

  const anySyncing = !!accounts?.some((a) => a.syncing);
  useEffect(() => {
    // A revoked device gets nothing but refusals until it is paired again.
    if (!focused || signIn || revoked) return;
    const timer = setInterval(load, anySyncing ? POLL_SYNCING_MS : POLL_IDLE_MS);
    return () => clearInterval(timer);
  }, [focused, signIn, revoked, anySyncing, load]);

  const onRefresh = async () => {
    setRefreshing(true);
    await load();
    setRefreshing(false);
  };

  const replace = (updated: AccountView) =>
    setAccounts((prev) => {
      if (!prev) return [updated];
      return prev.some((a) => a.id === updated.id)
        ? prev.map((a) => (a.id === updated.id ? updated : a))
        : [...prev, updated];
    });

  const onAdded = (account: AccountView) => {
    const repaired = !!signIn?.account;
    setSignIn(null);
    replace(account);
    Alert.alert(
      repaired ? 'Signed in again' : 'Account added',
      repaired
        ? `${account.name} works again on the server.`
        : `${account.name} was added to the server. Its first sync has started.`,
    );
    load();
  };

  if (signIn) {
    return (
      <ServerSignIn
        provider={signIn.provider}
        title={signIn.account ? `Sign in again: ${signIn.account.name}` : undefined}
        defaultLocale={signIn.account?.locale}
        onAdded={onAdded}
        onCancel={() => setSignIn(null)}
      />
    );
  }

  const name = serverLabel(connection);
  const pickable = ACCOUNT_PROVIDERS.filter((entry) => providers.some((p) => p.id === entry.id));
  const providerInfo = (id: string) => providers.find((p) => p.id === id);

  let body: React.ReactNode;
  if (accounts === null && error) {
    body = <ServerOffline serverName={name} detail={error} onRetry={onRefresh} retrying={refreshing} />;
  } else if (accounts === null) {
    body = <ActivityIndicator style={styles.spinner} color={colors.accent} />;
  } else {
    body = (
      <ScrollView
        contentContainerStyle={styles.content}
        refreshControl={<RefreshControl refreshing={refreshing} onRefresh={onRefresh} tintColor={colors.accent} />}
      >
        {!!error && (
          <TouchableOpacity style={styles.staleBar} onPress={onRefresh}>
            <Ionicons name="cloud-offline-outline" size={16} color={colors.warning} />
            <Text style={styles.staleText}>Can't reach {name} — showing the last state. Tap to retry.</Text>
          </TouchableOpacity>
        )}

        {accounts.length === 0 ? (
          <View style={styles.empty}>
            <Ionicons name="person-add-outline" size={48} color={colors.textSecondary} />
            <Text style={styles.emptyTitle}>No accounts on the server</Text>
            <Text style={styles.emptyText}>
              Add a store account and the server syncs its library and downloads the books.
            </Text>
          </View>
        ) : (
          accounts.map((account) => (
            <ServerAccountCard
              key={account.id}
              account={account}
              provider={providerInfo(account.provider)}
              now={now}
              onChanged={replace}
              onRemoved={(id) => setAccounts((prev) => prev?.filter((a) => a.id !== id) ?? prev)}
              onSyncStarted={(id) =>
                setAccounts((prev) => prev?.map((a) => (a.id === id ? { ...a, syncing: true } : a)) ?? prev)
              }
              onReauth={(acc) => {
                const info = providerInfo(acc.provider);
                if (info) setSignIn({ provider: info, account: acc });
                else Alert.alert('Not available', 'The server did not list this store.');
              }}
            />
          ))
        )}

        <Button
          title="Add Account"
          onPress={() => setShowPicker(true)}
          variant={accounts.length === 0 ? 'filled' : 'outlined'}
          state="primary"
          disabled={pickable.length === 0}
          style={styles.addButton}
        />
      </ScrollView>
    );
  }

  return (
    <SafeAreaView style={styles.container} edges={['top', 'left', 'right']}>
      <View style={styles.header}>
        <View style={styles.headerText}>
          <Text style={styles.headerTitle}>Accounts</Text>
          <Text style={styles.headerSubtitle} numberOfLines={1}>On {name}</Text>
        </View>
        {enabledProviders.librivox && (
          <TouchableOpacity
            style={styles.browseButton}
            onPress={() => navigation.navigate('LibriVoxBrowse')}
            accessibilityLabel="Browse LibriVox"
          >
            <LIBRIVOX_BROWSE.Icon size={18} color={colors[LIBRIVOX_BROWSE.tint]} />
            <Text style={styles.browseButtonText}>Browse LibriVox</Text>
          </TouchableOpacity>
        )}
      </View>

      {body}

      <ProviderPickerSheet
        visible={showPicker}
        providers={pickable}
        onSelect={(entry) => {
          setShowPicker(false);
          const info = providerInfo(entry.id);
          if (info) setSignIn({ provider: info });
        }}
        onClose={() => setShowPicker(false)}
      />
    </SafeAreaView>
  );
}

const createStyles = (theme: Theme) => ({
  container: { flex: 1, backgroundColor: theme.colors.background },
  header: {
    flexDirection: 'row' as const,
    justifyContent: 'space-between' as const,
    alignItems: 'center' as const,
    padding: theme.spacing.lg,
    borderBottomWidth: 1,
    borderBottomColor: theme.colors.border,
    gap: theme.spacing.md,
  },
  headerText: { flex: 1 },
  headerTitle: { ...theme.typography.title },
  headerSubtitle: { ...theme.typography.caption },
  browseButton: {
    flexDirection: 'row' as const,
    alignItems: 'center' as const,
    gap: theme.spacing.xs,
    paddingVertical: theme.spacing.xs,
    paddingHorizontal: theme.spacing.sm,
    borderRadius: 8,
    borderWidth: 1,
    borderColor: theme.colors.border,
  },
  browseButtonText: { ...theme.typography.caption, color: theme.colors.textPrimary },
  spinner: { marginTop: theme.spacing.xl },
  content: { padding: theme.spacing.lg, flexGrow: 1 },
  staleBar: {
    flexDirection: 'row' as const,
    alignItems: 'center' as const,
    gap: theme.spacing.sm,
    padding: theme.spacing.sm,
    marginBottom: theme.spacing.md,
    borderRadius: 8,
    borderWidth: 1,
    borderColor: theme.colors.warning,
  },
  staleText: { ...theme.typography.caption, flex: 1 },
  empty: {
    alignItems: 'center' as const,
    paddingVertical: theme.spacing.xl,
    gap: theme.spacing.sm,
  },
  emptyTitle: { ...theme.typography.subtitle, marginTop: theme.spacing.md },
  emptyText: { ...theme.typography.caption, textAlign: 'center' as const },
  addButton: { marginTop: theme.spacing.sm },
});
