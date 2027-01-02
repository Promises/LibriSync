/**
 * The Library offers a dismissible reminder to update older Audible registrations.
 * Accounts uses the same explanation for each affected account.
 */
import React from 'react';
import { View, Text, TouchableOpacity, Alert } from 'react-native';
import { Ionicons } from '@expo/vector-icons';
import { useStyles } from '../hooks/useStyles';
import { useTheme } from '../styles/theme';
import type { Theme } from '../hooks/useStyles';

interface Props {
  /** Show a dismiss (×) button. The parent persists the dismissal. */
  dismissible?: boolean;
  onDismiss?: () => void;
}

const INFO_TITLE = 'Update your Audible sign-in';
const INFO_BODY =
  "Each sign-in registers LibriSync with Audible as a device. Audible now refuses " +
  "downloads to the kind the marked accounts were registered as, and they keep it until " +
  "you sign in again.\n\n" +
  "In Accounts, select each marked Audible account, tap Sign In Again and use the " +
  "same Amazon login. This keeps your library, downloads and selected marketplaces. " +
  "Signing out first would remove the account and its settings.\n\n" +
  "The old registration stays on your Amazon account. You can remove it under Devices.";

/**
 * The shared explanation, used by this banner and the per-account warning badge.
 * With `onSignInAgain` (the Accounts tab, which knows the account) the alert offers
 * to start the re-sign-in straight away.
 */
export function showLegacyAccountInfo(onSignInAgain?: () => void) {
  Alert.alert(
    INFO_TITLE,
    INFO_BODY,
    onSignInAgain
      ? [
          { text: 'Not Now', style: 'cancel' },
          { text: 'Sign In Again', onPress: onSignInAgain },
        ]
      : [{ text: 'Got it' }],
  );
}

export default function LegacyAccountBanner({ dismissible = false, onDismiss }: Props) {
  const styles = useStyles(createStyles);
  const { colors } = useTheme();

  return (
    <View style={styles.container}>
      <Ionicons name="warning" size={20} color={colors.warning} style={styles.leadIcon} />
      <Text style={styles.message}>
        Audible no longer accepts an older sign-in. Sign in again to keep downloading.
      </Text>
      <TouchableOpacity
        onPress={() => showLegacyAccountInfo()}
        hitSlop={{ top: 8, bottom: 8, left: 8, right: 8 }}
        accessibilityLabel={INFO_TITLE}
        style={styles.iconButton}
      >
        <Ionicons name="information-circle-outline" size={22} color={colors.accent} />
      </TouchableOpacity>
      {dismissible && (
        <TouchableOpacity
          onPress={onDismiss}
          hitSlop={{ top: 8, bottom: 8, left: 8, right: 8 }}
          accessibilityLabel="Dismiss"
          style={styles.iconButton}
        >
          <Ionicons name="close" size={20} color={colors.textSecondary} />
        </TouchableOpacity>
      )}
    </View>
  );
}

const createStyles = (theme: Theme) => ({
  container: {
    flexDirection: 'row' as const,
    alignItems: 'center' as const,
    backgroundColor: theme.colors.backgroundSecondary,
    borderLeftWidth: 4,
    borderLeftColor: theme.colors.warning,
    borderRadius: 8,
    paddingVertical: theme.spacing.sm,
    paddingHorizontal: theme.spacing.md,
    marginHorizontal: theme.spacing.md,
    // Library-only: the book list below adds its own md top padding, so give the
    // banner an equal md gap above and no bottom margin — symmetric breathing room.
    marginTop: theme.spacing.md,
    marginBottom: 0,
    gap: theme.spacing.sm,
  },
  leadIcon: {
    marginRight: theme.spacing.xs,
  },
  message: {
    flex: 1,
    ...theme.typography.caption,
    color: theme.colors.textPrimary,
  },
  iconButton: {
    padding: theme.spacing.xs,
  },
});
