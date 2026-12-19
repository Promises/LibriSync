import React from 'react';
import { Text } from 'react-native';
import { useStyles } from '../hooks/useStyles';
import type { Theme } from '../hooks/useStyles';
import type { Book } from '../../modules/expo-rust-bridge';
import { isPlusTitle, plusLabel } from '../services/bookAvailability';

interface PlusAvailabilityProps {
  book: Book;
  /** `row`: a short caption for the library list; `detail`: a full sentence. */
  variant: 'row' | 'detail';
  /**
   * The accounts holding the book through Plus, by name. Pass when the book is linked to
   * more than one account; leave out otherwise.
   */
  accountNames?: string[];
}

/**
 * Marks an Audible Plus title and, when Audible gave one, the date it leaves the
 * library — so a borrowed book isn't mistaken for an owned one. Renders nothing for
 * other books.
 */
export default function PlusAvailability({ book, variant, accountNames }: PlusAvailabilityProps) {
  const styles = useStyles(createStyles);
  if (!isPlusTitle(book)) return null;

  const text = plusLabel(book, variant, accountNames);

  return (
    <Text style={variant === 'row' ? styles.row : styles.detail} numberOfLines={variant === 'row' ? 1 : undefined}>
      {text}
    </Text>
  );
}

const createStyles = (theme: Theme) => ({
  row: {
    ...theme.typography.caption,
    color: theme.colors.info,
    marginTop: theme.spacing.xs,
  },
  detail: {
    ...theme.typography.body,
    color: theme.colors.info,
    marginBottom: theme.spacing.xs,
  },
});
