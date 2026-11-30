import React from 'react';
import { View, Text } from 'react-native';
import { Ionicons } from '@expo/vector-icons';
import Button from '../Button';
import { useStyles } from '../../hooks/useStyles';
import type { Theme } from '../../hooks/useStyles';
import { useTheme } from '../../styles/theme';

interface Props {
  serverName: string;
  detail: string | null;
  onRetry: () => void;
  retrying?: boolean;
}

/** "Can't reach <server>" with the reason and a retry — library and accounts share it. */
export default function ServerOffline({ serverName, detail, onRetry, retrying = false }: Props) {
  const styles = useStyles(createStyles);
  const { colors } = useTheme();

  return (
    <View style={styles.container}>
      <Ionicons name="cloud-offline-outline" size={48} color={colors.textSecondary} />
      <Text style={styles.title}>Can't reach {serverName}</Text>
      <Text style={styles.text}>
        Check that this phone is online and can reach the server.
        {detail ? `\n\n${detail}` : ''}
      </Text>
      <Button title="Retry" onPress={onRetry} variant="filled" state="primary" loading={retrying} style={styles.button} />
    </View>
  );
}

const createStyles = (theme: Theme) => ({
  container: {
    flex: 1,
    justifyContent: 'center' as const,
    alignItems: 'center' as const,
    padding: theme.spacing.lg,
    gap: theme.spacing.sm,
  },
  title: { ...theme.typography.subtitle, marginTop: theme.spacing.md, textAlign: 'center' as const },
  text: { ...theme.typography.caption, textAlign: 'center' as const },
  button: { marginTop: theme.spacing.md, alignSelf: 'stretch' as const },
});
