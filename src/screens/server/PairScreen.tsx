/**
 * Target of `librisync://pair?url=…&code=…` — the link behind the web UI's QR code
 * when it is opened by the system camera rather than the in-app scanner.
 *
 * Asks before pairing: a link can be opened from anywhere, so connecting needs the
 * user's say-so even though the code itself is the credential.
 */
import React from 'react';
import { View, Text, TouchableOpacity, ScrollView } from 'react-native';
import { SafeAreaView } from 'react-native-safe-area-context';
import { Ionicons } from '@expo/vector-icons';
import Button from '../../components/Button';
import Banner from '../../components/server/Banner';
import MoveAccountsStep from '../../components/server/MoveAccountsStep';
import { normaliseServerUrl, usePairing } from '../../components/server/usePairing';
import { hostOf, serverLabel } from '../../components/server/serverUi';
import { useStyles } from '../../hooks/useStyles';
import type { Theme } from '../../hooks/useStyles';
import { useTheme } from '../../styles/theme';
import { useServer } from '../../services/server/ServerContext';

/** The `librisync://pair?url=…&code=…` query, as route params. */
export type PairScreenParams = { url?: string; code?: string } | undefined;

export default function PairScreen({ navigation, route }: any) {
  const styles = useStyles(createStyles);
  const { colors } = useTheme();
  const server = useServer();
  const { busy, error, connection, run } = usePairing();
  const params: NonNullable<PairScreenParams> = route?.params ?? {};
  const url = params.url ? normaliseServerUrl(params.url) : null;
  const code = params.code?.trim() ?? '';

  if (connection) {
    return (
      <MoveAccountsStep
        serverName={serverLabel(connection)}
        onDone={() => navigation.popToTop()}
      />
    );
  }

  const leave = () => (navigation.canGoBack() ? navigation.goBack() : navigation.navigate('SettingsMain'));

  let body: React.ReactNode;
  if (server.connection) {
    body = (
      <>
        <Banner tone="info" title={`Already connected to ${serverLabel(server.connection)}`}>
          Disconnect in Settings first to pair this phone with a different server.
        </Banner>
        <Button title="Back to Settings" onPress={() => navigation.navigate('SettingsMain')} variant="outlined" state="primary" />
      </>
    );
  } else if (!url || !code) {
    body = (
      <>
        <Banner tone="error" title="This pairing link is incomplete">
          It needs both the server address and a pairing code. Scan the QR code again, or enter
          the details by hand.
        </Banner>
        <Button
          title="Enter details"
          onPress={() => navigation.replace('ConnectServer')}
          variant="filled"
          state="primary"
        />
      </>
    );
  } else {
    body = (
      <>
        <Ionicons name="server-outline" size={48} color={colors.accent} style={styles.icon} />
        <Text style={styles.title}>Connect to {hostOf(url)}?</Text>
        <Text style={styles.lead}>
          This phone will use the LibriSync Server at this address for its library, accounts and
          downloads. Only connect to a server you run or trust.
        </Text>
        <View style={styles.card}>
          <Text style={styles.label}>Server</Text>
          <Text style={styles.value} selectable>{url}</Text>
          <Text style={[styles.label, styles.spaced]}>Pairing code</Text>
          <Text style={[styles.value, styles.code]}>{code}</Text>
        </View>
        {!!error && <Banner tone="error" title="Could not connect">{error}</Banner>}
        <Button title="Connect" onPress={() => run('code', url, code)} variant="filled" state="primary" loading={busy} />
        <Button title="Cancel" onPress={leave} variant="outlined" state="neutral" disabled={busy} />
        {!!error && (
          <TouchableOpacity onPress={() => navigation.replace('ConnectServer')} style={styles.linkRow}>
            <Text style={styles.link}>Enter the details by hand instead</Text>
          </TouchableOpacity>
        )}
      </>
    );
  }

  return (
    <SafeAreaView style={styles.container} edges={['top', 'left', 'right']}>
      <View style={styles.header}>
        <TouchableOpacity onPress={leave} accessibilityLabel="Back" style={styles.back}>
          <Ionicons name="arrow-back" size={24} color={colors.textPrimary} />
        </TouchableOpacity>
        <Text style={styles.headerTitle}>Pair with Server</Text>
      </View>
      <ScrollView contentContainerStyle={styles.content}>{body}</ScrollView>
    </SafeAreaView>
  );
}

const createStyles = (theme: Theme) => ({
  container: { flex: 1, backgroundColor: theme.colors.background },
  header: {
    flexDirection: 'row' as const,
    alignItems: 'center' as const,
    padding: theme.spacing.lg,
    borderBottomWidth: 1,
    borderBottomColor: theme.colors.border,
    gap: theme.spacing.md,
  },
  back: { padding: theme.spacing.xs },
  headerTitle: { ...theme.typography.subtitle, flex: 1 },
  content: { padding: theme.spacing.lg, gap: theme.spacing.md },
  icon: { alignSelf: 'center' as const },
  title: { ...theme.typography.subtitle, textAlign: 'center' as const },
  lead: { ...theme.typography.body },
  card: {
    backgroundColor: theme.colors.backgroundSecondary,
    padding: theme.spacing.md,
    borderRadius: 8,
    borderWidth: 1,
    borderColor: theme.colors.border,
  },
  label: { ...theme.typography.caption, textTransform: 'uppercase' as const },
  spaced: { marginTop: theme.spacing.md },
  value: { ...theme.typography.body, fontWeight: '600' as const, marginTop: theme.spacing.xs },
  code: { fontFamily: theme.typography.mono.fontFamily, letterSpacing: theme.spacing.xs },
  linkRow: { alignItems: 'center' as const, paddingVertical: theme.spacing.sm },
  link: { ...theme.typography.caption, color: theme.colors.link },
});
