import React from 'react';
import { View, Text, Modal, TouchableOpacity } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { Ionicons } from '@expo/vector-icons';
import { useStyles } from '../../hooks/useStyles';
import type { Theme } from '../../hooks/useStyles';
import { useTheme } from '../../styles/theme';

interface Props {
  visible: boolean;
  title: string;
  subtitle?: string;
  onClose: () => void;
  children: React.ReactNode;
}

/** The app's bottom sheet (same shape as ProviderPickerSheet): scrim, title, close. */
export default function BottomSheet({ visible, title, subtitle, onClose, children }: Props) {
  const styles = useStyles(createStyles);
  const { colors, spacing } = useTheme();
  const insets = useSafeAreaInsets();

  return (
    <Modal visible={visible} transparent animationType="slide" onRequestClose={onClose}>
      <TouchableOpacity style={styles.overlay} activeOpacity={1} onPress={onClose}>
        <View
          style={[styles.sheet, { paddingBottom: insets.bottom + spacing.lg }]}
          onStartShouldSetResponder={() => true}
        >
          <View style={styles.header}>
            <Text style={styles.title} numberOfLines={2}>{title}</Text>
            <TouchableOpacity onPress={onClose} accessibilityLabel="Close">
              <Ionicons name="close" size={24} color={colors.textPrimary} />
            </TouchableOpacity>
          </View>
          {!!subtitle && <Text style={styles.subtitle}>{subtitle}</Text>}
          {children}
        </View>
      </TouchableOpacity>
    </Modal>
  );
}

const createStyles = (theme: Theme) => ({
  overlay: {
    flex: 1,
    // Polar Night in both schemes: a dark scrim reads as "behind" in light mode too.
    backgroundColor: (theme.isDark ? theme.colors.background : theme.colors.textPrimary) + '99',
    justifyContent: 'flex-end' as const,
  },
  sheet: {
    backgroundColor: theme.colors.background,
    borderTopLeftRadius: 20,
    borderTopRightRadius: 20,
    padding: theme.spacing.lg,
    maxHeight: '85%' as const,
  },
  header: {
    flexDirection: 'row' as const,
    justifyContent: 'space-between' as const,
    alignItems: 'center' as const,
    marginBottom: theme.spacing.sm,
  },
  title: {
    ...theme.typography.subtitle,
    flex: 1,
    marginRight: theme.spacing.md,
  },
  subtitle: {
    ...theme.typography.caption,
    marginBottom: theme.spacing.md,
  },
});
