import React from 'react';
import { View, Text } from 'react-native';
import { Ionicons } from '@expo/vector-icons';
import { useStyles } from '../../hooks/useStyles';
import type { Theme } from '../../hooks/useStyles';
import { useTheme } from '../../styles/theme';

type Tone = 'info' | 'warning' | 'error' | 'success';

const ICONS: Record<Tone, keyof typeof Ionicons.glyphMap> = {
  info: 'information-circle',
  warning: 'warning',
  error: 'alert-circle',
  success: 'checkmark-circle',
};

interface Props {
  tone: Tone;
  title: string;
  children?: React.ReactNode;
  /** Shown under the text, e.g. a "Sign in again" button. */
  action?: React.ReactNode;
}

/** A tinted notice inside a card: cooldowns, expired sign-ins, failures. */
export default function Banner({ tone, title, children, action }: Props) {
  const styles = useStyles(createStyles);
  const { colors } = useTheme();
  const color = colors[tone];

  return (
    <View style={[styles.banner, { borderColor: color, backgroundColor: color + '1A' }]}>
      <View style={styles.titleRow}>
        <Ionicons name={ICONS[tone]} size={18} color={color} />
        <Text style={[styles.title, { color }]}>{title}</Text>
      </View>
      {typeof children === 'string' ? <Text style={styles.body}>{children}</Text> : children}
      {action}
    </View>
  );
}

const createStyles = (theme: Theme) => ({
  banner: {
    borderWidth: 1,
    borderRadius: 8,
    padding: theme.spacing.md,
    gap: theme.spacing.sm,
    marginBottom: theme.spacing.sm,
  },
  titleRow: {
    flexDirection: 'row' as const,
    alignItems: 'center' as const,
    gap: theme.spacing.sm,
  },
  title: {
    ...theme.typography.body,
    fontWeight: '600' as const,
    flex: 1,
  },
  body: {
    ...theme.typography.caption,
    color: theme.colors.textPrimary,
  },
});
