import React from 'react';
import { Text, TouchableOpacity, ScrollView } from 'react-native';
import { Ionicons } from '@expo/vector-icons';
import BottomSheet from './BottomSheet';
import { useStyles } from '../../hooks/useStyles';
import type { Theme } from '../../hooks/useStyles';
import { useTheme } from '../../styles/theme';

export type Option<T> = { value: T; label: string; description?: string };

interface Props<T> {
  visible: boolean;
  title: string;
  options: Option<T>[];
  selected: T;
  onSelect: (value: T) => void;
  onClose: () => void;
}

/** Pick one value from a list — the library's filter and sort menus. */
export default function OptionSheet<T>({ visible, title, options, selected, onSelect, onClose }: Props<T>) {
  const styles = useStyles(createStyles);
  const { colors } = useTheme();

  return (
    <BottomSheet visible={visible} title={title} onClose={onClose}>
      <ScrollView>
        {options.map((option) => {
          const isSelected = option.value === selected;
          return (
            <TouchableOpacity
              key={String(option.value)}
              style={[styles.option, isSelected && styles.optionSelected]}
              onPress={() => {
                onSelect(option.value);
                onClose();
              }}
              accessibilityRole="radio"
              accessibilityState={{ selected: isSelected }}
            >
              <Text style={styles.optionText}>{option.label}</Text>
              {!!option.description && <Text style={styles.optionDescription}>{option.description}</Text>}
              {isSelected && (
                <Ionicons name="checkmark" size={20} color={colors.accent} style={styles.check} />
              )}
            </TouchableOpacity>
          );
        })}
      </ScrollView>
    </BottomSheet>
  );
}

const createStyles = (theme: Theme) => ({
  option: {
    paddingVertical: theme.spacing.sm,
    paddingHorizontal: theme.spacing.md,
    paddingRight: theme.spacing.xl + theme.spacing.md,
    borderRadius: 8,
    marginBottom: theme.spacing.xs,
  },
  optionSelected: {
    backgroundColor: theme.colors.accent + '20',
  },
  optionText: {
    ...theme.typography.body,
  },
  optionDescription: {
    ...theme.typography.caption,
    marginTop: theme.spacing.xs,
  },
  check: {
    position: 'absolute' as const,
    right: theme.spacing.md,
    top: theme.spacing.sm,
  },
});
