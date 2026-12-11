/**
 * Warns that one or more Audible accounts are registered with a device profile
 * Audible no longer grants download licences to (see isLegacyAudibleRegistration).
 * Their downloads fall back to the legacy AAX path where Audible allows it — far
 * larger files, so slower — and fail where it doesn't. Shown on the Library list,
 * dismissible permanently. The Accounts tab
 * instead marks each affected account with a warning icon that opens the same
 * explanation (showLegacyAccountInfo).
 *
 * Visibility is decided by the parent (via hasLegacyAudibleAccounts); this
 * component only renders the banner.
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

const INFO_TITLE = 'Why to sign in again';
const INFO_BODY =
  "One or more of your Audible accounts were signed in before an app update that " +
  "changed how the app registers with Audible.\n\n" +
  "Audible now refuses downloads to the old registration. Where it can, the app " +
  "falls back to a slower legacy method, but some books can't be downloaded that " +
  "way at all.\n\n" +
  "To fix it: open the Accounts tab, select the affected Audible account, tap Sign In " +
  "Again, and sign in with the same Amazon login. The account keeps its library, " +
  "downloaded books, and the other marketplaces it reads; only the registration is " +
  "replaced. The old registration stays listed on your Amazon account; you can remove " +
  "it on your store's Amazon site (e.g. amazon.com) under Devices.\n\n" +
  "Don't sign out and back in instead: signing out removes the account, so its other " +
  "marketplaces would have to be checked and ticked again.";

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
        Some Audible accounts need to be signed in again for downloads to work.
      </Text>
      <TouchableOpacity
        onPress={() => showLegacyAccountInfo()}
        hitSlop={{ top: 8, bottom: 8, left: 8, right: 8 }}
        accessibilityLabel="Why to sign in again"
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
