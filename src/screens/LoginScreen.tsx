import React, { useState, useRef, useEffect } from 'react';
import { View, Text, Alert, ActivityIndicator, TouchableOpacity, ScrollView } from 'react-native';
import { SafeAreaView } from 'react-native-safe-area-context';
import { WebView } from 'react-native-webview';
import { Ionicons } from '@expo/vector-icons';
import {
  getAudibleRegistrationOptions,
  initiateOAuth,
  prepareSignIn,
  isAudibleSignInCallback,
  completeOAuthFlow,
  audibleAccountFromRegistration,
  RustBridgeError,
} from '../../modules/expo-rust-bridge';
import type { Account, AudibleFamily, Locale } from '../../modules/expo-rust-bridge';
import { useProviders } from '../contexts/ProvidersContext';
import { DEMO_ACCOUNT } from '../services/demo/demoData';
import { useStyles } from '../hooks/useStyles';
import { useTheme } from '../styles/theme';
import type { Theme } from '../hooks/useStyles';

interface LoginScreenProps {
  onLoginSuccess: (account: Account) => void;
  onCancel?: () => void;
  title?: string;
  /**
   * Re-authentication keeps the existing store and lets the user switch devices.
   */
  regionCode?: string;
  initialFamily?: AudibleFamily;
}

interface Region {
  code: string;
  name: string;
  domain: string;
  flag: string;
}

type SignIn = ReturnType<typeof initiateOAuth> & { region: Region };

const REGIONS: Region[] = [
  { code: 'us', name: 'United States', domain: 'audible.com', flag: '🇺🇸' },
  { code: 'uk', name: 'United Kingdom', domain: 'audible.co.uk', flag: '🇬🇧' },
  { code: 'de', name: 'Germany', domain: 'audible.de', flag: '🇩🇪' },
  { code: 'fr', name: 'France', domain: 'audible.fr', flag: '🇫🇷' },
  { code: 'ca', name: 'Canada', domain: 'audible.ca', flag: '🇨🇦' },
  { code: 'au', name: 'Australia', domain: 'audible.com.au', flag: '🇦🇺' },
  { code: 'it', name: 'Italy', domain: 'audible.it', flag: '🇮🇹' },
  { code: 'es', name: 'Spain', domain: 'audible.es', flag: '🇪🇸' },
  { code: 'in', name: 'India', domain: 'audible.in', flag: '🇮🇳' },
  { code: 'jp', name: 'Japan', domain: 'audible.co.jp', flag: '🇯🇵' },
  { code: 'br', name: 'Brazil', domain: 'audible.com.br', flag: '🇧🇷' },
];

export default function LoginScreen({
  onLoginSuccess,
  onCancel,
  title = 'Log in to Audible',
  regionCode,
  initialFamily,
}: LoginScreenProps) {
  const styles = useStyles(createStyles);
  const { colors } = useTheme();
  const { profilesChecked } = useProviders();
  const [options, setOptions] = useState(getAudibleRegistrationOptions);
  const [choice, setChoice] = useState<AudibleFamily>();
  const preferred = choice ?? initialFamily;
  const family = preferred && options?.available.includes(preferred) ? preferred : options?.default_family;
  const [isLoading, setIsLoading] = useState(false);
  const [signIn, setSignIn] = useState<SignIn | null>(null);
  const [cookiesReady, setCookiesReady] = useState(false);
  const [status, setStatus] = useState('Select your Audible region');
  // Events may arrive twice before React renders, or after a WebView is gone.
  // Only the current attempt can prepare cookies or exchange a code.
  const active = useRef<{
    attempt: SignIn;
    phase: 'blank' | 'preparing' | 'ready' | 'exchanging';
  } | null>(null);

  const fixedRegion = regionCode
    ? REGIONS.find((region) => region.code === regionCode.toLowerCase()) ?? null
    : null;
  // A store we don't list: signing in to any other would be another account, so offer
  // nothing (not the full picker, and not Demo Mode) and say why.
  const unknownRegion = !!regionCode && !fixedRegion;
  const offeredRegions = fixedRegion ? [fixedRegion] : unknownRegion ? [] : REGIONS;

  // The picker follows profile updates. An open WebView keeps the registration
  // Rust chose for its serial until the user finishes or goes back.
  useEffect(() => {
    if (profilesChecked && !active.current) setOptions(getAudibleRegistrationOptions());
  }, [profilesChecked]);

  const handleBackToRegionPicker = () => {
    active.current = null;
    setOptions(getAudibleRegistrationOptions());
    setSignIn(null);
    setCookiesReady(false);
    setIsLoading(false);
    setStatus('Select your Audible region');
  };

  const showSignInError = (error: unknown) => {
    handleBackToRegionPicker();
    Alert.alert(
      'Authentication Error',
      error instanceof RustBridgeError ? error.message : 'Failed to sign in. Please try again.',
    );
  };

  const handleRegionSelect = (region: Region) => {
    try {
      setStatus('Preparing sign-in…');
      setIsLoading(true);
      // Use the device shown in the picker even if Rust just loaded a new default.
      const attempt = { ...initiateOAuth(region.code, family ? { family } : undefined), region };
      active.current = { attempt, phase: 'blank' };
      setSignIn(attempt);
    } catch (error) {
      showSignInError(error);
    }
  };

  // On Android an incognito WebView clears cookies when it mounts. Let it load
  // a local blank page first, then seed this account's cookies before navigation.
  const prepareWebView = async (attempt: SignIn) => {
    const session = active.current;
    if (session?.attempt !== attempt || session.phase !== 'blank') return;
    session.phase = 'preparing';
    try {
      await prepareSignIn(attempt.region.code, attempt.deviceSerial);
      if (active.current !== session) return;
      session.phase = 'ready';
      setStatus('Loading Audible sign-in…');
      setCookiesReady(true);
    } catch (error) {
      if (active.current === session) showSignInError(error);
    }
  };

  const exchangeCode = async (attempt: SignIn, url: string) => {
    const session = active.current;
    if (session?.attempt !== attempt || session.phase !== 'ready') return;
    session.phase = 'exchanging';
    setStatus('Signing in…');
    setIsLoading(true);
    try {
      const { region, deviceSerial, pkceVerifier } = attempt;
      const tokens = await completeOAuthFlow(url, region.code, deviceSerial, pkceVerifier);
      if (active.current !== session) return;

      const locale: Locale = {
        country_code: region.code,
        name: region.name,
        domain: region.domain,
        with_username: region.code !== 'jp',
      };

      onLoginSuccess(audibleAccountFromRegistration(tokens, locale));
    } catch (error) {
      if (active.current === session) showSignInError(error);
    }
  };

  // Only consume the selected store's exact HTTPS redirect, before the WebView
  // tries to render it. Some Android WebViews report it only as a navigation.
  const handleCallback = (url: string): boolean => {
    if (!signIn || !cookiesReady) return false;
    if (!isAudibleSignInCallback(url, signIn.redirectUri)) return false;
    void exchangeCode(signIn, url);
    return true;
  };

  useEffect(() => () => { active.current = null; }, []);

  // Demo mode: skip OAuth entirely and sign in with a fake Audible account
  // backed by free LibriVox books. Replicates the full Audible UI offline.
  const handleDemoMode = () => {
    console.log('[LoginScreen] Entering demo mode (no OAuth)');
    onLoginSuccess(DEMO_ACCOUNT);
  };

  return (
    <SafeAreaView style={styles.container} edges={['top', 'left', 'right']}>
      {signIn ? (
        <>
          <View style={styles.webViewHeader}>
            <TouchableOpacity
              style={styles.backButton}
              onPress={handleBackToRegionPicker}
            >
              <Text style={styles.backButtonText}>← Back</Text>
            </TouchableOpacity>
            <View style={styles.regionInfo}>
              <Text style={styles.regionInfoText}>
                {signIn.region.flag} {signIn.region.name}
              </Text>
            </View>
          </View>
          <View style={styles.webView}>
            <WebView
              key={signIn.deviceSerial}
              source={cookiesReady ? { uri: signIn.url } : { html: '<!doctype html>' }}
              incognito
              onShouldStartLoadWithRequest={({ url }) => !handleCallback(url)}
              onNavigationStateChange={({ url }) => { handleCallback(url); }}
              onLoadStart={() => {
                if (active.current?.attempt === signIn) setIsLoading(true);
              }}
              onLoad={() => {
                if (!cookiesReady) void prepareWebView(signIn);
              }}
              onLoadEnd={() => {
                const session = active.current;
                if (cookiesReady && session?.attempt === signIn && session.phase === 'ready') {
                  setIsLoading(false);
                }
              }}
            />
            {isLoading && (
              <View style={styles.loadingOverlay}>
                <ActivityIndicator size="large" color={colors.accent} />
                <Text style={styles.statusText}>{status}</Text>
              </View>
            )}
          </View>
        </>
      ) : (
        <ScrollView contentContainerStyle={styles.regionPickerContainer}>
          <Text style={styles.title}>{title}</Text>
          {unknownRegion ? (
            <Text style={styles.errorText}>
              {`This account belongs to an Audible store LibriSync doesn't support `
                + `("${regionCode}"), so it can't be signed in again here.`}
            </Text>
          ) : (
            <Text style={styles.subtitle}>
              {fixedRegion
                ? 'Sign in with the same Amazon account as before'
                : 'Select your region to continue'}
            </Text>
          )}

          {!unknownRegion && options && (
            <View style={styles.devicePicker}>
              <Text style={styles.deviceLabel}>Register this account as</Text>
              <View style={styles.deviceRow} accessibilityRole="radiogroup">
                {options.available.map((option) => {
                  const selected = option === family;
                  const name = option === 'iphone' ? 'iPhone' : 'Android';
                  return (
                    <TouchableOpacity
                      key={option}
                      accessibilityRole="radio"
                      accessibilityLabel={name}
                      accessibilityState={{ checked: selected }}
                      style={[styles.deviceOption, selected && { borderColor: colors.accent }]}
                      onPress={() => setChoice(option)}
                      disabled={isLoading}
                    >
                      <Ionicons
                        name={selected ? 'radio-button-on' : 'radio-button-off'}
                        color={selected ? colors.accent : colors.textSecondary}
                        size={20}
                      />
                      <Text style={styles.regionName}>{name}</Text>
                    </TouchableOpacity>
                  );
                })}
              </View>
            </View>
          )}

          {onCancel && (
            <TouchableOpacity
              style={styles.cancelButton}
              onPress={onCancel}
              disabled={isLoading}
            >
              <Text style={styles.cancelButtonText}>Back to Accounts</Text>
            </TouchableOpacity>
          )}

          <View style={styles.regionGrid}>
            {!regionCode && (
              <TouchableOpacity
                style={[styles.regionCard, styles.demoCard]}
                onPress={handleDemoMode}
                disabled={isLoading}
              >
                <Text style={styles.regionName}>🎬 Demo Mode</Text>
                <Text style={styles.regionDomain}>no login</Text>
              </TouchableOpacity>
            )}
            {offeredRegions.map((region) => (
              <TouchableOpacity
                key={region.code}
                style={styles.regionCard}
                onPress={() => handleRegionSelect(region)}
                disabled={isLoading}
              >
                <Text style={styles.regionName}>
                  {fixedRegion ? 'Continue with ' : ''}{region.flag} {region.name}
                </Text>
                <Text style={styles.regionDomain}>{region.domain}</Text>
              </TouchableOpacity>
            ))}
          </View>

          {isLoading && (
            <View style={styles.loadingContainer}>
              <ActivityIndicator size="large" color={colors.accent} />
              <Text style={styles.statusText}>{status}</Text>
            </View>
          )}
        </ScrollView>
      )}
    </SafeAreaView>
  );
}

const createStyles = (theme: Theme) => ({
  container: {
    flex: 1,
    backgroundColor: theme.colors.background,
  },
  webViewHeader: {
    flexDirection: 'row' as const,
    alignItems: 'center' as const,
    padding: theme.spacing.md,
    backgroundColor: theme.colors.backgroundSecondary,
    borderBottomWidth: 1,
    borderBottomColor: theme.colors.border,
  },
  backButton: {
    padding: theme.spacing.sm,
    marginRight: theme.spacing.md,
  },
  backButtonText: {
    ...theme.typography.body,
    color: theme.colors.accent,
    fontWeight: '600' as const,
  },
  regionInfo: {
    flex: 1,
    alignItems: 'center' as const,
  },
  regionInfoText: {
    ...theme.typography.body,
    fontWeight: '600' as const,
  },
  webView: {
    flex: 1,
  },
  regionPickerContainer: {
    flexGrow: 1,
    padding: theme.spacing.lg,
  },
  title: {
    ...theme.typography.title,
    marginBottom: theme.spacing.sm,
    textAlign: 'center' as const,
  },
  subtitle: {
    ...theme.typography.body,
    textAlign: 'center' as const,
    marginBottom: theme.spacing.xl,
    color: theme.colors.textSecondary,
  },
  errorText: {
    ...theme.typography.body,
    textAlign: 'center' as const,
    marginBottom: theme.spacing.xl,
    color: theme.colors.error,
  },
  devicePicker: {
    gap: theme.spacing.sm,
    marginBottom: theme.spacing.md,
  },
  deviceLabel: {
    ...theme.typography.body,
    fontWeight: '600' as const,
    textAlign: 'center' as const,
  },
  deviceRow: {
    flexDirection: 'row' as const,
    gap: theme.spacing.sm,
  },
  deviceOption: {
    flex: 1,
    minHeight: 48,
    flexDirection: 'row' as const,
    alignItems: 'center' as const,
    justifyContent: 'center' as const,
    gap: theme.spacing.sm,
    borderWidth: 1,
    borderRadius: 12,
    borderColor: theme.colors.border,
    backgroundColor: theme.colors.backgroundSecondary,
  },
  // Same shape as a region card, with a subtle accent border to hint it's special.
  demoCard: {
    borderColor: theme.colors.accent,
  },
  regionGrid: {
    gap: theme.spacing.md,
  },
  cancelButton: {
    padding: theme.spacing.md,
    marginBottom: theme.spacing.md,
    alignItems: 'center' as const,
  },
  cancelButtonText: {
    ...theme.typography.body,
    color: theme.colors.accent,
    fontWeight: '600' as const,
  },
  regionCard: {
    backgroundColor: theme.colors.backgroundSecondary,
    padding: theme.spacing.lg,
    borderRadius: 12,
    borderWidth: 1,
    borderColor: theme.colors.border,
    alignItems: 'center' as const,
    gap: theme.spacing.xs,
  },
  // regionFlag: {
  //   fontSize: 40,
  //   marginBottom: theme.spacing.xs,
  // },
  regionName: {
    ...theme.typography.body,
    fontWeight: '600' as const,
    textAlign: 'center' as const,
  },
  regionDomain: {
    ...theme.typography.caption,
    color: theme.colors.textSecondary,
  },
  loadingContainer: {
    marginTop: theme.spacing.xl,
    alignItems: 'center' as const,
  },
  loadingOverlay: {
    position: 'absolute' as const,
    top: 0,
    left: 0,
    right: 0,
    bottom: 0,
    backgroundColor: `${theme.colors.background}E6`, // 90% opacity
    justifyContent: 'center' as const,
    alignItems: 'center' as const,
    zIndex: 1000,
  },
  statusText: {
    ...theme.typography.body,
    marginTop: theme.spacing.md,
    textAlign: 'center' as const,
  },
});
