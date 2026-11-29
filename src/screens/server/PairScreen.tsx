/**
 * PLACEHOLDER — the connected-mode screens replace this with the real pairing screen
 * (scan QR / enter URL + code / API key → pair → offer to move phone accounts).
 *
 * It exists so the navigator and the `librisync://pair?url=…&code=…` deep link have a
 * route to land on. The link's query arrives as `route.params` (`url`, `code`).
 */
import React from 'react';
import { Text } from 'react-native';
import { SafeAreaView } from 'react-native-safe-area-context';
import { useStyles } from '../../hooks/useStyles';
import type { Theme } from '../../hooks/useStyles';

export type PairScreenParams = { url?: string; code?: string } | undefined;

export default function PairScreen() {
  const styles = useStyles(createStyles);
  return (
    <SafeAreaView style={styles.container}>
      <Text style={styles.title}>Connect to LibriSync Server</Text>
    </SafeAreaView>
  );
}

const createStyles = (theme: Theme) => ({
  container: {
    flex: 1,
    backgroundColor: theme.colors.background,
    padding: theme.spacing.lg,
  },
  title: {
    ...theme.typography.subtitle,
  },
});
