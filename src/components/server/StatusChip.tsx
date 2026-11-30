import React from 'react';
import { View, Text } from 'react-native';
import { Ionicons } from '@expo/vector-icons';
import { useStyles } from '../../hooks/useStyles';
import type { Theme } from '../../hooks/useStyles';
import { useTheme } from '../../styles/theme';
import type { StateMeta } from './serverUi';

/** One small labelled state ("On server", "Not on phone"), tinted by its tone. */
export default function StatusChip({ meta }: { meta: StateMeta }) {
  const styles = useStyles(createStyles);
  const { colors } = useTheme();
  const color = colors[meta.tone];

  return (
    <View
      style={[styles.chip, { borderColor: color }]}
      accessibilityLabel={meta.label}
    >
      <Ionicons name={meta.icon as keyof typeof Ionicons.glyphMap} size={12} color={color} />
      <Text style={[styles.text, { color }]} numberOfLines={1}>
        {meta.label}
      </Text>
    </View>
  );
}

const createStyles = (theme: Theme) => ({
  chip: {
    flexDirection: 'row' as const,
    alignItems: 'center' as const,
    gap: theme.spacing.xs,
    borderWidth: 1,
    borderRadius: 12,
    paddingHorizontal: theme.spacing.sm,
    paddingVertical: theme.spacing.xs / 2,
    backgroundColor: theme.colors.background,
    alignSelf: 'flex-start' as const,
  },
  text: {
    ...theme.typography.caption,
    fontWeight: '600' as const,
  },
});
