/**
 * Signing a store account in **on the server** (server/API.md "Sign-in flows"):
 * Audible device code (default) or external browser (fallback), Libro.fm / Chirp
 * email + password. The phone never sees the store tokens — the server keeps them.
 *
 * Used by ServerAccountsScreen (Add account, Sign in again) and the connect flow's
 * move-accounts step.
 */
import React, { useCallback, useEffect, useRef, useState } from 'react';
import {
  View,
  Text,
  TextInput,
  TouchableOpacity,
  ScrollView,
  ActivityIndicator,
  Linking,
  Alert,
} from 'react-native';
import { SafeAreaView } from 'react-native-safe-area-context';
import { Ionicons } from '@expo/vector-icons';
import Button from '../Button';
import Banner from './Banner';
import OptionSheet from './OptionSheet';
import { useStyles } from '../../hooks/useStyles';
import type { Theme } from '../../hooks/useStyles';
import { useTheme } from '../../styles/theme';
import { copyTextToClipboard } from '../../../modules/expo-rust-bridge';
import type { AccountView, DeviceCodeSession, ProviderInfo } from '../../services/server/types';
import { errorText, formatCountdown, hostOf, useNow, useServerClient } from './serverUi';

const POLL_MS = 4_000;

export interface ServerSignInProps {
  provider: ProviderInfo;
  /** Audible marketplace to preselect — the phone account's, or the account being repaired. */
  defaultLocale?: string | null;
  /** Libro.fm / Chirp email to prefill. */
  defaultEmail?: string | null;
  title?: string;
  onAdded: (account: AccountView) => void;
  onCancel: () => void;
}

/** The preferred marketplace if the store has it, else the US one, else the first. */
function pickLocale(provider: ProviderInfo, preferred?: string | null): string {
  const byCode = (code: string) =>
    provider.locales.find((l) => l.code.toLowerCase() === code.toLowerCase())?.code;
  return (preferred && byCode(preferred)) || byCode('us') || provider.locales[0]?.code || '';
}

/** "amazon.co.uk/code" from https://www.amazon.co.uk/code */
function siteOf(url: string): string {
  const path = url.replace(/^[a-z]+:\/\/[^/]+/i, '').replace(/\/$/, '');
  return `${hostOf(url).replace(/^www\./, '')}${path}`;
}

export default function ServerSignIn(props: ServerSignInProps) {
  const { provider, title, onCancel } = props;
  const styles = useStyles(createStyles);
  const canDeviceCode = provider.loginMethods.includes('deviceCode');
  const canExternal = provider.loginMethods.includes('externalBrowser');
  const canCredentials = provider.loginMethods.includes('credentials');
  const [method, setMethod] = useState<'deviceCode' | 'externalBrowser' | 'credentials'>(
    canDeviceCode ? 'deviceCode' : canExternal ? 'externalBrowser' : 'credentials',
  );

  return (
    <SafeAreaView style={styles.container} edges={['top', 'left', 'right']}>
      <View style={styles.header}>
        <TouchableOpacity onPress={onCancel} accessibilityLabel="Back" style={styles.back}>
          <BackIcon />
        </TouchableOpacity>
        <View style={styles.headerText}>
          <Text style={styles.headerTitle} numberOfLines={1}>{title || `Add ${provider.name}`}</Text>
          <Text style={styles.headerSubtitle}>Signs in on your LibriSync Server</Text>
        </View>
      </View>
      <ScrollView contentContainerStyle={styles.content} keyboardShouldPersistTaps="handled">
        {method === 'deviceCode' && <DeviceCodeFlow {...props} />}
        {method === 'externalBrowser' && <ExternalBrowserFlow {...props} />}
        {method === 'credentials' && canCredentials && <CredentialsFlow {...props} />}

        {method === 'deviceCode' && canExternal && (
          <TouchableOpacity onPress={() => setMethod('externalBrowser')} style={styles.switchLink}>
            <Text style={styles.link}>Code not accepted? Sign in through a browser instead</Text>
          </TouchableOpacity>
        )}
        {method === 'externalBrowser' && canDeviceCode && (
          <TouchableOpacity onPress={() => setMethod('deviceCode')} style={styles.switchLink}>
            <Text style={styles.link}>Back to signing in with a code</Text>
          </TouchableOpacity>
        )}
      </ScrollView>
    </SafeAreaView>
  );
}

function BackIcon() {
  const { colors } = useTheme();
  return <Ionicons name="arrow-back" size={24} color={colors.textPrimary} />;
}

function MarketplaceRow({ provider, value, onChange }: {
  provider: ProviderInfo;
  value: string;
  onChange: (code: string) => void;
}) {
  const styles = useStyles(createStyles);
  const { colors } = useTheme();
  const [open, setOpen] = useState(false);
  if (provider.locales.length === 0) return null;
  const name = provider.locales.find((l) => l.code === value)?.name ?? value;

  return (
    <>
      <Text style={styles.label}>Marketplace</Text>
      <TouchableOpacity style={styles.select} onPress={() => setOpen(true)} accessibilityRole="button">
        <Text style={styles.selectText}>{name}</Text>
        <Ionicons name="chevron-down" size={18} color={colors.textSecondary} />
      </TouchableOpacity>
      <Text style={styles.hint}>The Audible store your account belongs to.</Text>
      <OptionSheet
        visible={open}
        title="Marketplace"
        options={provider.locales.map((l) => ({ value: l.code, label: l.name }))}
        selected={value}
        onSelect={onChange}
        onClose={() => setOpen(false)}
      />
    </>
  );
}

// ---- Audible: device code -------------------------------------------------------------

function DeviceCodeFlow({ provider, defaultLocale, onAdded }: ServerSignInProps) {
  const api = useServerClient();
  const styles = useStyles(createStyles);
  const { colors } = useTheme();
  const now = useNow();
  const [locale, setLocale] = useState(() => pickLocale(provider, defaultLocale));
  const [session, setSession] = useState<DeviceCodeSession | null>(null);
  const [starting, setStarting] = useState(false);
  const [startError, setStartError] = useState<string | null>(null);
  const [pollError, setPollError] = useState<string | null>(null);
  const pendingId = useRef<string | null>(null);
  const finished = useRef(false);

  const cancelPending = useCallback(() => {
    const id = pendingId.current;
    pendingId.current = null;
    if (!id) return;
    try {
      api().cancelDeviceCodeLogin(id).catch(() => undefined);
    } catch {
      // Disconnected meanwhile: the session expires on its own.
    }
  }, [api]);

  // Leaving the screen with a code still pending cancels the session on the server.
  useEffect(() => cancelPending, [cancelPending]);

  const start = async () => {
    cancelPending();
    setStarting(true);
    setStartError(null);
    setPollError(null);
    try {
      const next = await api().startDeviceCodeLogin(locale);
      pendingId.current = next.sessionId;
      setSession(next);
    } catch (e) {
      setStartError(errorText(e));
    } finally {
      setStarting(false);
    }
  };

  // Poll while pending.
  useEffect(() => {
    if (!session || session.status !== 'pending') return;
    const timer = setTimeout(async () => {
      try {
        const next = await api().pollDeviceCodeLogin(session.sessionId);
        setPollError(null);
        setSession(next);
      } catch (e) {
        setPollError(errorText(e));
        // Keep polling: a dropped request must not end the sign-in.
        setSession((s) => (s ? { ...s } : s));
      }
    }, POLL_MS);
    return () => clearTimeout(timer);
  }, [session]);

  useEffect(() => {
    if (session?.status === 'registered' && session.account && !finished.current) {
      finished.current = true;
      pendingId.current = null;
      onAdded(session.account);
    }
    if (session && session.status !== 'pending') pendingId.current = null;
  }, [session, onAdded]);

  if (!session) {
    return (
      <View style={styles.flow}>
        <Text style={styles.lead}>
          You get a short code to enter on Amazon's website. Signing in happens on Amazon's own
          page, so 2-step verification works as usual.
        </Text>
        <MarketplaceRow provider={provider} value={locale} onChange={setLocale} />
        {!!startError && <Banner tone="error" title="Could not get a code">{startError}</Banner>}
        <Button title="Get sign-in code" onPress={start} variant="filled" state="primary" loading={starting} />
      </View>
    );
  }

  const remaining = (new Date(session.expiresAt).getTime() - now) / 1000;
  const expired = session.status === 'expired' || (session.status === 'pending' && remaining <= 0);
  const site = siteOf(session.verificationUrl);

  if (session.status === 'error') {
    return (
      <View style={styles.flow}>
        <Banner tone="error" title="Sign-in failed">
          {session.message ?? 'Amazon did not complete the registration.'}
        </Banner>
        <Button title="Try again" onPress={start} variant="filled" state="primary" loading={starting} />
      </View>
    );
  }

  if (session.status === 'registered') {
    return (
      <View style={styles.flow}>
        <Banner tone="success" title="Signed in">
          {session.account ? `${session.account.name} was added to the server.` : 'The account was added.'}
        </Banner>
      </View>
    );
  }

  if (expired) {
    return (
      <View style={styles.flow}>
        <Banner tone="warning" title="The code expired">
          {`Codes are valid for a few minutes. Get a new one and enter it on ${site}.`}
        </Banner>
        <Button title="Get a new code" onPress={start} variant="filled" state="primary" loading={starting} />
      </View>
    );
  }

  const copy = () => {
    try {
      copyTextToClipboard(session.publicCode);
      Alert.alert('Copied', 'The code is on the clipboard.');
    } catch (e) {
      Alert.alert('Copy failed', errorText(e));
    }
  };

  return (
    <View style={styles.flow}>
      <Text style={styles.step}>1. Open {site} — the button below opens it on this phone.</Text>
      <Text style={styles.step}>2. Sign in with the Amazon account you use for Audible.</Text>
      <Text style={styles.step}>3. Enter this code:</Text>

      <View style={styles.codeBox}>
        <Text style={styles.code} selectable accessibilityLabel={`Sign-in code ${session.publicCode}`}>
          {session.publicCode}
        </Text>
        <TouchableOpacity style={styles.copyButton} onPress={copy} accessibilityLabel="Copy code">
          <Ionicons name="copy-outline" size={18} color={colors.accent} />
          <Text style={styles.copyText}>Copy</Text>
        </TouchableOpacity>
      </View>

      <Button
        title={`Open ${site}`}
        onPress={() => Linking.openURL(session.verificationUrl).catch((e) => Alert.alert('Could not open', errorText(e)))}
        variant="filled"
        state="primary"
      />

      <View style={styles.waiting}>
        <ActivityIndicator size="small" color={colors.accent} />
        <Text style={styles.waitingText}>
          Waiting for you to enter the code… expires in {formatCountdown(remaining)}
        </Text>
      </View>
      {!!pollError && (
        <Text style={styles.hint}>Lost contact with the server ({pollError}); still trying.</Text>
      )}
    </View>
  );
}

// ---- Audible: external browser --------------------------------------------------------

function ExternalBrowserFlow({ provider, defaultLocale, onAdded }: ServerSignInProps) {
  const api = useServerClient();
  const styles = useStyles(createStyles);
  const { colors } = useTheme();
  const [locale, setLocale] = useState(() => pickLocale(provider, defaultLocale));
  const [started, setStarted] = useState<{ sessionId: string; url: string } | null>(null);
  const [responseUrl, setResponseUrl] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const start = async () => {
    setBusy(true);
    setError(null);
    try {
      const next = await api().startExternalLogin(locale);
      setStarted(next);
      Linking.openURL(next.url).catch(() => undefined);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  const finish = async () => {
    if (!started || !responseUrl.trim()) return;
    setBusy(true);
    setError(null);
    try {
      onAdded(await api().submitExternalLogin(started.sessionId, responseUrl.trim()));
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  if (!started) {
    return (
      <View style={styles.flow}>
        <Text style={styles.lead}>
          Use this only if the code sign-in does not accept your account. It is meant for older
          Audible accounts that were never merged into an Amazon account.
        </Text>
        <MarketplaceRow provider={provider} value={locale} onChange={setLocale} />
        {!!error && <Banner tone="error" title="Could not start sign-in">{error}</Banner>}
        <Button title="Continue" onPress={start} variant="filled" state="primary" loading={busy} />
      </View>
    );
  }

  const looksRight = /maplanding|openid\.oa2\.authorization_code/.test(responseUrl);

  return (
    <View style={styles.flow}>
      <Text style={styles.step}>1. Open the sign-in page and sign in.</Text>
      <Button
        title="Open sign-in page"
        onPress={() => Linking.openURL(started.url).catch((e) => Alert.alert('Could not open', errorText(e)))}
        variant="outlined"
        state="primary"
      />
      <Text style={styles.step}>
        2. After signing in you land on a page that says “Page not found” or similar. That is
        expected — only its address matters.
      </Text>
      <Text style={styles.step}>3. Copy the whole address from the browser's address bar and paste it below.</Text>

      <Text style={styles.label}>Address of the final page</Text>
      <TextInput
        style={[styles.input, styles.multiline]}
        value={responseUrl}
        onChangeText={setResponseUrl}
        placeholder="https://www.audible…/ap/maplanding?openid.oa2.authorization_code=…"
        placeholderTextColor={colors.textSecondary}
        autoCapitalize="none"
        autoCorrect={false}
        multiline
        editable={!busy}
      />
      <Text style={styles.hint}>
        {responseUrl.trim() && !looksRight
          ? 'This does not look like the final sign-in address.'
          : 'It contains “maplanding”. The session is valid for 15 minutes.'}
      </Text>
      {!!error && <Banner tone="error" title="Sign-in failed">{error}</Banner>}
      <Button
        title="Add account"
        onPress={finish}
        variant="filled"
        state="primary"
        loading={busy}
        disabled={!responseUrl.trim()}
      />
    </View>
  );
}

// ---- Libro.fm / Chirp: email + password -----------------------------------------------

function CredentialsFlow({ provider, defaultEmail, onAdded }: ServerSignInProps) {
  const api = useServerClient();
  const styles = useStyles(createStyles);
  const { colors } = useTheme();
  const [email, setEmail] = useState(defaultEmail ?? '');
  const [password, setPassword] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const submit = async () => {
    if (!email.trim() || !password) return;
    setBusy(true);
    setError(null);
    try {
      const account = await api().credentialsLogin(
        provider.id as 'librofm' | 'chirp' | 'audiobooksdotcom',
        email.trim(),
        password,
      );
      setPassword('');
      onAdded(account);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <View style={styles.flow}>
      <Text style={styles.lead}>Sign in with your {provider.name} email and password.</Text>
      {(provider.id === 'chirp' || provider.id === 'audiobooksdotcom') && (
        <Text style={styles.hint}>
          Accounts created with Google, Apple or Amazon sign-in have no password and cannot be
          added.
        </Text>
      )}
      <Text style={styles.label}>Email</Text>
      <TextInput
        style={styles.input}
        value={email}
        onChangeText={setEmail}
        placeholder="you@example.com"
        placeholderTextColor={colors.textSecondary}
        autoCapitalize="none"
        keyboardType="email-address"
        autoComplete="email"
        autoCorrect={false}
        editable={!busy}
      />
      <Text style={styles.label}>Password</Text>
      <TextInput
        style={styles.input}
        value={password}
        onChangeText={setPassword}
        placeholder="Password"
        placeholderTextColor={colors.textSecondary}
        secureTextEntry
        autoCapitalize="none"
        autoComplete="password"
        autoCorrect={false}
        editable={!busy}
      />
      {!!error && <Banner tone="error" title="Sign-in failed">{error}</Banner>}
      <Button
        title="Add account"
        onPress={submit}
        variant="filled"
        state="primary"
        loading={busy}
        disabled={!email.trim() || !password}
      />
    </View>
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
  headerText: { flex: 1 },
  headerTitle: { ...theme.typography.subtitle },
  headerSubtitle: { ...theme.typography.caption },
  content: { padding: theme.spacing.lg, gap: theme.spacing.md },
  flow: { gap: theme.spacing.md },
  lead: { ...theme.typography.body },
  step: { ...theme.typography.body },
  label: { ...theme.typography.body, fontWeight: '600' as const },
  hint: { ...theme.typography.caption },
  link: { ...theme.typography.caption, color: theme.colors.link },
  switchLink: { paddingVertical: theme.spacing.sm, alignItems: 'center' as const },
  select: {
    flexDirection: 'row' as const,
    justifyContent: 'space-between' as const,
    alignItems: 'center' as const,
    backgroundColor: theme.colors.backgroundSecondary,
    borderWidth: 1,
    borderColor: theme.colors.border,
    borderRadius: 8,
    paddingHorizontal: theme.spacing.md,
    paddingVertical: theme.spacing.sm,
  },
  selectText: { ...theme.typography.body },
  input: {
    backgroundColor: theme.colors.backgroundSecondary,
    borderWidth: 1,
    borderColor: theme.colors.border,
    borderRadius: 8,
    paddingHorizontal: theme.spacing.md,
    paddingVertical: theme.spacing.sm,
    ...theme.typography.body,
    color: theme.colors.textPrimary,
  },
  multiline: {
    minHeight: theme.spacing.xl * 3,
    textAlignVertical: 'top' as const,
  },
  codeBox: {
    alignItems: 'center' as const,
    gap: theme.spacing.sm,
    paddingVertical: theme.spacing.lg,
    backgroundColor: theme.colors.backgroundSecondary,
    borderRadius: 12,
    borderWidth: 1,
    borderColor: theme.colors.accent,
  },
  code: {
    ...theme.typography.title,
    fontFamily: theme.typography.mono.fontFamily,
    letterSpacing: theme.spacing.sm,
    color: theme.colors.textPrimary,
  },
  copyButton: {
    flexDirection: 'row' as const,
    alignItems: 'center' as const,
    gap: theme.spacing.xs,
    paddingVertical: theme.spacing.xs,
    paddingHorizontal: theme.spacing.md,
  },
  copyText: { ...theme.typography.body, color: theme.colors.accent, fontWeight: '600' as const },
  waiting: {
    flexDirection: 'row' as const,
    alignItems: 'center' as const,
    gap: theme.spacing.sm,
  },
  waitingText: { ...theme.typography.caption, flex: 1 },
});
