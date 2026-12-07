/**
 * The connect flow's last step: offer to move each of the phone's own store accounts
 * to the server. "Moving" means signing the same store in again on the server — the
 * phone's tokens never leave the phone — after which the phone copy is paused.
 */
import React, { useEffect, useState } from 'react';
import { View, Text, ScrollView, ActivityIndicator } from 'react-native';
import { SafeAreaView } from 'react-native-safe-area-context';
import { Ionicons } from '@expo/vector-icons';
import Button from '../Button';
import Banner from './Banner';
import ServerSignIn from './ServerSignIn';
import { useStyles } from '../../hooks/useStyles';
import type { Theme } from '../../hooks/useStyles';
import { useTheme } from '../../styles/theme';
import { accountProvider, getAllAccounts, initializeDatabase } from '../../../modules/expo-rust-bridge';
import type { Account } from '../../../modules/expo-rust-bridge';
import { getDatabasePath } from '../../utils/appPaths';
import { isDemoAccount } from '../../services/demo/demoMode';
import { getLocaleCode } from '../../services/providers/audible';
import { providerEntry } from '../../services/providers/registry';
import { getMovedAccountIds, markAccountMoved } from '../../services/server/movedAccounts';
import type { ProviderInfo } from '../../services/server/types';
import { errorText, useServerClient } from './serverUi';

const STORE_PROVIDERS = new Set<string>(['audible', 'librofm', 'chirp', 'audiobooksdotcom']);

/** `onServer`: the server already has an account with this id — nothing to move. */
type RowState = 'pending' | 'moved' | 'skipped' | 'onServer';

interface Props {
  serverName: string;
  onDone: () => void;
}

export default function MoveAccountsStep({ serverName, onDone }: Props) {
  const api = useServerClient();
  const styles = useStyles(createStyles);
  const { colors } = useTheme();
  const [accounts, setAccounts] = useState<Account[] | null>(null);
  const [providers, setProviders] = useState<ProviderInfo[]>([]);
  const [providersError, setProvidersError] = useState<string | null>(null);
  const [rows, setRows] = useState<Record<string, RowState>>({});
  const [signingIn, setSigningIn] = useState<{ account: Account; provider: ProviderInfo } | null>(null);

  useEffect(() => {
    let cancelled = false;
    (async () => {
      try {
        const dbPath = getDatabasePath();
        initializeDatabase(dbPath);
        // Unscoped on purpose: every store's accounts are offered.
        const all = await getAllAccounts(dbPath);
        const moved = await getMovedAccountIds();
        // Account ids are built the same way on the phone and the server (Audible
        // `<user>:<cc>`, Libro.fm email, Chirp `chirp:<id>`), so an equal id means the
        // server already has this account. If the server can't be asked, offer every one.
        const onServer = new Set<string>();
        try {
          for (const acc of await api().listAccounts()) onServer.add(acc.id);
        } catch (error) {
          console.warn('[MoveAccountsStep] Could not list the server accounts:', error);
        }
        if (cancelled) return;
        const stores = all.filter(
          (acc) => STORE_PROVIDERS.has(accountProvider(acc)) && !isDemoAccount(acc),
        );
        setAccounts(stores);
        setRows(Object.fromEntries(
          stores.map((acc): [string, RowState] => [
            acc.account_id,
            onServer.has(acc.account_id) ? 'onServer'
              : moved.includes(acc.account_id) ? 'moved' : 'pending',
          ]),
        ));
      } catch (error) {
        console.error('[MoveAccountsStep] Could not read phone accounts:', error);
        if (!cancelled) setAccounts([]);
      }
    })();
    (async () => {
      try {
        const list = await api().providers();
        if (!cancelled) setProviders(list);
      } catch (e) {
        if (!cancelled) setProvidersError(errorText(e));
      }
    })();
    return () => { cancelled = true; };
  }, [api]);

  const setRow = (id: string, state: RowState) => setRows((prev) => ({ ...prev, [id]: state }));

  if (signingIn) {
    const { account, provider } = signingIn;
    const isAudible = provider.id === 'audible';
    return (
      <ServerSignIn
        provider={provider}
        title={`Move ${providerEntry(accountProvider(account)).formatName(account)}`}
        defaultLocale={isAudible ? getLocaleCode(account) || null : null}
        defaultEmail={isAudible ? null : account.account_name}
        onAdded={async () => {
          try {
            await markAccountMoved(account.account_id);
          } catch (error) {
            console.error('[MoveAccountsStep] Could not record the move:', error);
          }
          setRow(account.account_id, 'moved');
          setSigningIn(null);
        }}
        onCancel={() => setSigningIn(null)}
      />
    );
  }

  return (
    <SafeAreaView style={styles.container} edges={['top', 'left', 'right']}>
      <ScrollView contentContainerStyle={styles.content}>
        <Ionicons name="checkmark-circle" size={48} color={colors.success} style={styles.icon} />
        <Text style={styles.title}>Connected to {serverName}</Text>
        <Text style={styles.lead}>
          Your library, accounts and downloads now come from the server. You can move this
          phone's store accounts to it: sign each one in again on the server — your passwords and
          tokens are not copied off the phone.
        </Text>
        <Text style={styles.lead}>
          While connected, the phone's own accounts are paused — not synced and not used for
          downloads, whether you move them or skip them. They resume when you disconnect.
        </Text>

        {!!providersError && (
          <Banner tone="warning" title="Could not load the server's stores">{providersError}</Banner>
        )}

        {accounts === null ? (
          <ActivityIndicator color={colors.accent} />
        ) : accounts.length === 0 ? (
          <Text style={styles.caption}>
            This phone has no store accounts. Add accounts to the server from the Accounts tab.
          </Text>
        ) : (
          accounts.map((account) => {
            const entry = providerEntry(accountProvider(account));
            const provider = providers.find((p) => p.id === entry.id);
            const state = rows[account.account_id] ?? 'pending';
            return (
              <View key={account.account_id} style={styles.card}>
                <View style={styles.cardHeader}>
                  <View style={styles.iconBox}>
                    <entry.Icon size={20} color={colors[entry.tint]} />
                  </View>
                  <View style={styles.cardText}>
                    <Text style={styles.name}>{entry.formatName(account)}</Text>
                    <Text style={styles.caption}>{entry.name}</Text>
                  </View>
                  {state === 'moved' && (
                    <Text style={[styles.badge, { color: colors.success }]}>Moved</Text>
                  )}
                  {state === 'skipped' && <Text style={styles.badge}>Skipped</Text>}
                  {state === 'onServer' && (
                    <Text style={[styles.badge, { color: colors.success }]}>Already on the server</Text>
                  )}
                </View>
                {state === 'pending' && (
                  provider ? (
                    <View style={styles.actions}>
                      <Button
                        title="Sign in on server"
                        onPress={() => setSigningIn({ account, provider })}
                        variant="filled"
                        state="primary"
                        style={styles.actionButton}
                      />
                      <Button
                        title="Skip"
                        onPress={() => setRow(account.account_id, 'skipped')}
                        variant="outlined"
                        state="neutral"
                        style={styles.actionButton}
                      />
                    </View>
                  ) : (
                    <View style={styles.actions}>
                      <Text style={[styles.caption, styles.cardText]}>
                        {providers.length > 0
                          ? `This server does not support ${entry.name}.`
                          : 'Waiting for the server…'}
                      </Text>
                      <Button
                        title="Skip"
                        onPress={() => setRow(account.account_id, 'skipped')}
                        variant="outlined"
                        state="neutral"
                      />
                    </View>
                  )
                )}
              </View>
            );
          })
        )}

        <Button title="Done" onPress={onDone} variant="filled" state="primary" style={styles.done} />
      </ScrollView>
    </SafeAreaView>
  );
}

const createStyles = (theme: Theme) => ({
  container: { flex: 1, backgroundColor: theme.colors.background },
  content: { padding: theme.spacing.lg, gap: theme.spacing.md },
  icon: { alignSelf: 'center' as const },
  title: { ...theme.typography.subtitle, textAlign: 'center' as const },
  lead: { ...theme.typography.body },
  caption: { ...theme.typography.caption },
  card: {
    backgroundColor: theme.colors.backgroundSecondary,
    padding: theme.spacing.md,
    borderRadius: 8,
    borderWidth: 1,
    borderColor: theme.colors.border,
    gap: theme.spacing.md,
  },
  cardHeader: {
    flexDirection: 'row' as const,
    alignItems: 'center' as const,
    gap: theme.spacing.sm,
  },
  iconBox: {
    width: theme.spacing.xl,
    height: theme.spacing.xl,
    borderRadius: 8,
    backgroundColor: theme.colors.backgroundTertiary,
    justifyContent: 'center' as const,
    alignItems: 'center' as const,
  },
  cardText: { flex: 1 },
  name: { ...theme.typography.body, fontWeight: '600' as const },
  badge: { ...theme.typography.caption, fontWeight: '600' as const },
  actions: {
    flexDirection: 'row' as const,
    alignItems: 'center' as const,
    gap: theme.spacing.sm,
  },
  actionButton: { flex: 1 },
  done: { marginTop: theme.spacing.md },
});
