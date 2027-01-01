/**
 * Settings → Connect to LibriSync Server.
 *
 * Three ways in, all ending with this phone holding its own revocable device token:
 * scan the web UI's QR code, type the URL + pairing code, or type the URL + the
 * server's API key (used once for the exchange, never stored). Then the move-accounts
 * step offers to move the phone's store accounts to the server.
 */
import React, { useState } from 'react';
import {
  View,
  Text,
  TextInput,
  TouchableOpacity,
  ScrollView,
  Alert,
  Linking,
  PermissionsAndroid,
  KeyboardAvoidingView,
  Platform,
} from 'react-native';
import { SafeAreaView } from 'react-native-safe-area-context';
import { Ionicons } from '@expo/vector-icons';
import Button from '../../components/Button';
import Banner from '../../components/server/Banner';
import MoveAccountsStep from '../../components/server/MoveAccountsStep';
import { scanQrCode } from '../../../modules/expo-rust-bridge';
import { usePairing, type PairMethod } from '../../components/server/usePairing';
import { errorText, serverLabel } from '../../components/server/serverUi';
import { useStyles } from '../../hooks/useStyles';
import type { Theme } from '../../hooks/useStyles';
import { useTheme } from '../../styles/theme';
import { parsePairingLink } from '../../services/server/connection';

export default function ConnectServerScreen({ navigation }: any) {
  const styles = useStyles(createStyles);
  const { colors } = useTheme();
  const { busy, error, setError, connection, run } = usePairing();
  const [method, setMethod] = useState<PairMethod>('code');
  const [url, setUrl] = useState('');
  const [code, setCode] = useState('');
  const [apiKey, setApiKey] = useState('');

  if (connection) {
    return (
      <MoveAccountsStep
        serverName={serverLabel(connection)}
        onDone={() => navigation.popToTop()}
      />
    );
  }

  // The permission is asked for here, on the tap — never on opening the screen.
  const startScan = async () => {
    try {
      const permission = await PermissionsAndroid.request(PermissionsAndroid.PERMISSIONS.CAMERA);
      if (permission === PermissionsAndroid.RESULTS.GRANTED) {
        const data = await scanQrCode(
          "Point the camera at the pairing QR code under Settings → Devices in the server's web UI.",
        );
        if (data !== null) onScanned(data);
        return;
      }
      Alert.alert(
        'Camera not allowed',
        'LibriSync needs the camera only to scan the pairing code. You can allow it in the system settings, or enter the address and code by hand.',
        permission === PermissionsAndroid.RESULTS.NEVER_ASK_AGAIN
          ? [
              { text: 'Cancel', style: 'cancel' },
              { text: 'Open Settings', onPress: () => Linking.openSettings() },
            ]
          : [{ text: 'OK' }],
      );
    } catch (e) {
      Alert.alert('Camera unavailable', errorText(e));
    }
  };

  const onScanned = (data: string) => {
    const link = parsePairingLink(data);
    if (!link) {
      Alert.alert(
        'Not a pairing code',
        'That QR code is not a LibriSync Server pairing code. Use the one under Settings → Devices in the server\'s web UI.',
      );
      return;
    }
    setUrl(link.serverUrl);
    setCode(link.code);
    setMethod('code');
    run('code', link.serverUrl, link.code);
  };

  const connect = () => {
    setError(null);
    run(method, url, method === 'code' ? code : apiKey).finally(() => setApiKey(''));
  };

  return (
    <SafeAreaView style={styles.container} edges={['top', 'left', 'right']}>
      <View style={styles.header}>
        <TouchableOpacity onPress={() => navigation.goBack()} accessibilityLabel="Back" style={styles.back}>
          <Ionicons name="arrow-back" size={24} color={colors.textPrimary} />
        </TouchableOpacity>
        <Text style={styles.headerTitle}>Connect to Server</Text>
      </View>

      <KeyboardAvoidingView style={styles.flex} behavior={Platform.OS === 'ios' ? 'padding' : undefined}>
        <ScrollView contentContainerStyle={styles.content} keyboardShouldPersistTaps="handled">
          <Text style={styles.lead}>
            With a LibriSync Server, the server keeps your store accounts and downloads the books.
            This phone browses the server's library and pulls books onto the phone.
          </Text>

          {Platform.OS === 'android' && (
            <>
              <View style={styles.card}>
                <Text style={styles.cardTitle}>Scan the QR code</Text>
                <Text style={styles.caption}>
                  In the server's web UI, open Settings → Devices and pair a phone.
                </Text>
                <Button
                  title="Scan QR code"
                  onPress={startScan}
                  variant="filled"
                  state="primary"
                  disabled={busy}
                />
              </View>

              <Text style={styles.divider}>or enter the details</Text>
            </>
          )}

          <View style={styles.card}>
            <View style={styles.segment} accessibilityRole="tablist">
              {(['code', 'apiKey'] as PairMethod[]).map((m) => (
                <TouchableOpacity
                  key={m}
                  style={[styles.segmentItem, method === m && styles.segmentItemActive]}
                  onPress={() => {
                    setMethod(m);
                    setError(null);
                  }}
                  accessibilityRole="tab"
                  accessibilityState={{ selected: method === m }}
                >
                  <Text style={[styles.segmentText, method === m && styles.segmentTextActive]}>
                    {m === 'code' ? 'Pairing code' : 'Use the API key'}
                  </Text>
                </TouchableOpacity>
              ))}
            </View>

            <Text style={styles.label}>Server address</Text>
            <TextInput
              style={styles.input}
              value={url}
              onChangeText={setUrl}
              placeholder="https://librisync.example.com"
              placeholderTextColor={colors.textSecondary}
              autoCapitalize="none"
              autoCorrect={false}
              keyboardType="url"
              editable={!busy}
            />

            {method === 'code' ? (
              <>
                <Text style={styles.label}>Pairing code</Text>
                <TextInput
                  style={[styles.input, styles.codeInput]}
                  value={code}
                  onChangeText={setCode}
                  placeholder="ABCD2345"
                  placeholderTextColor={colors.textSecondary}
                  autoCapitalize="characters"
                  autoCorrect={false}
                  maxLength={16}
                  editable={!busy}
                />
                <Text style={styles.caption}>
                  Shown next to the QR code. A code works once and expires after 10 minutes.
                </Text>
              </>
            ) : (
              <>
                <Text style={styles.label}>API key</Text>
                <TextInput
                  style={styles.input}
                  value={apiKey}
                  onChangeText={setApiKey}
                  placeholder="API key"
                  placeholderTextColor={colors.textSecondary}
                  secureTextEntry
                  autoCapitalize="none"
                  autoCorrect={false}
                  editable={!busy}
                />
                <Text style={styles.caption}>
                  Found in the server's web UI under Settings → General. It's only used once to
                  connect this phone and isn't stored.
                </Text>
              </>
            )}

            {!!error && <Banner tone="error" title="Could not connect">{error}</Banner>}

            <Button title="Connect" onPress={connect} variant="filled" state="primary" loading={busy} />
          </View>
        </ScrollView>
      </KeyboardAvoidingView>

    </SafeAreaView>
  );
}

const createStyles = (theme: Theme) => ({
  container: { flex: 1, backgroundColor: theme.colors.background },
  flex: { flex: 1 },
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
  lead: { ...theme.typography.body },
  card: {
    backgroundColor: theme.colors.backgroundSecondary,
    padding: theme.spacing.md,
    borderRadius: 8,
    borderWidth: 1,
    borderColor: theme.colors.border,
    gap: theme.spacing.sm,
  },
  cardTitle: { ...theme.typography.body, fontWeight: '600' as const },
  caption: { ...theme.typography.caption },
  divider: {
    ...theme.typography.caption,
    textAlign: 'center' as const,
    textTransform: 'uppercase' as const,
  },
  label: { ...theme.typography.body, fontWeight: '600' as const, marginTop: theme.spacing.sm },
  input: {
    backgroundColor: theme.colors.background,
    borderWidth: 1,
    borderColor: theme.colors.border,
    borderRadius: 8,
    paddingHorizontal: theme.spacing.md,
    paddingVertical: theme.spacing.sm,
    ...theme.typography.body,
    color: theme.colors.textPrimary,
  },
  codeInput: {
    fontFamily: theme.typography.mono.fontFamily,
    letterSpacing: theme.spacing.xs,
  },
  segment: {
    flexDirection: 'row' as const,
    borderRadius: 8,
    borderWidth: 1,
    borderColor: theme.colors.border,
    overflow: 'hidden' as const,
  },
  segmentItem: {
    flex: 1,
    paddingVertical: theme.spacing.sm,
    alignItems: 'center' as const,
  },
  segmentItemActive: { backgroundColor: theme.colors.accent },
  segmentText: { ...theme.typography.caption, fontWeight: '600' as const },
  segmentTextActive: { color: theme.colors.background },
});
