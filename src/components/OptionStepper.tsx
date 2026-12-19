import React from 'react';
import { View, Text, TouchableOpacity } from 'react-native';
import { Ionicons } from '@expo/vector-icons';
import { useStyles } from '../hooks/useStyles';
import { useTheme } from '../styles/theme';
import type { Theme } from '../hooks/useStyles';

interface OptionStepperProps<T> {
  /** The choices, in order. */
  options: readonly T[];
  value: T;
  onChange: (value: T) => void;
  /** How a choice reads in the middle of the stepper. */
  format: (value: T) => string;
  disabled?: boolean;
  /** Names the setting for screen readers ("Daily auto-download limit"). */
  accessibilityLabel: string;
}

/**
 * A − value + control that steps through a fixed list of choices: for settings with a
 * handful of sensible values, where a text field would invite typos and an Alert can't
 * show more than three buttons on Android.
 */
export default function OptionStepper<T>({
  options,
  value,
  onChange,
  format,
  disabled = false,
  accessibilityLabel,
}: OptionStepperProps<T>) {
  const styles = useStyles(createStyles);
  const { colors, typography } = useTheme();
  // Icons sized to the type scale rather than a number of their own.
  const iconSize = typography.subtitle.fontSize;

  // A stored value that isn't one of the options steps from the nearest end.
  const index = options.indexOf(value);
  const canDecrease = !disabled && index !== 0;
  const canIncrease = !disabled && index !== options.length - 1;

  const step = (delta: -1 | 1) => {
    const from = index === -1 ? (delta > 0 ? -1 : options.length) : index;
    const next = options[from + delta];
    if (next !== undefined) onChange(next);
  };

  return (
    <View style={styles.stepper} accessibilityLabel={accessibilityLabel}>
      <TouchableOpacity
        style={styles.stepButton}
        onPress={() => step(-1)}
        disabled={!canDecrease}
        accessibilityLabel={`Decrease ${accessibilityLabel}`}
      >
        <Ionicons name="remove" size={iconSize} color={canDecrease ? colors.accent : colors.textTertiary} />
      </TouchableOpacity>
      <Text style={styles.stepValue}>{format(value)}</Text>
      <TouchableOpacity
        style={styles.stepButton}
        onPress={() => step(1)}
        disabled={!canIncrease}
        accessibilityLabel={`Increase ${accessibilityLabel}`}
      >
        <Ionicons name="add" size={iconSize} color={canIncrease ? colors.accent : colors.textTertiary} />
      </TouchableOpacity>
    </View>
  );
}

const createStyles = (theme: Theme) => ({
  stepper: {
    flexDirection: 'row' as const,
    alignItems: 'center' as const,
    backgroundColor: theme.colors.backgroundTertiary,
    borderRadius: theme.spacing.sm,
    borderWidth: 1,
    borderColor: theme.colors.border,
  },
  stepButton: {
    paddingHorizontal: theme.spacing.sm,
    paddingVertical: theme.spacing.sm,
  },
  stepValue: {
    ...theme.typography.caption,
    color: theme.colors.textPrimary,
    minWidth: theme.spacing.xl,
    textAlign: 'center' as const,
  },
});
