/**
 * Book detail for the connected library: metadata from the server, both states, and
 * the same actions as the row.
 */
import React, { useEffect, useState } from 'react';
import { View, Text, ScrollView, Image, ActivityIndicator } from 'react-native';
import { Ionicons } from '@expo/vector-icons';
import BottomSheet from './BottomSheet';
import Banner from './Banner';
import Button from '../Button';
import StatusChip from './StatusChip';
import { useStyles } from '../../hooks/useStyles';
import type { Theme } from '../../hooks/useStyles';
import { useTheme } from '../../styles/theme';
import { sourceDisplay } from '../../services/providers/registry';
import { useServer } from '../../services/server/ServerContext';
import type { PhoneState } from '../../services/server/phoneState';
import type { AccountView, BookView } from '../../services/server/types';
import { ACTION_LABELS, availableActions, type BookAction } from './bookActions';
import {
  BOOK_STATUS_META,
  PHONE_STATE_META,
  errorText,
  formatDate,
  formatDateTime,
  formatLength,
  useServerClient,
} from './serverUi';

interface Props {
  book: BookView | null;
  phone: PhoneState;
  cooling: AccountView | undefined;
  accounts: AccountView[];
  busy: boolean;
  onAction: (book: BookView, action: BookAction) => void;
  onClose: () => void;
}

export default function ServerBookSheet({
  book,
  phone,
  cooling,
  accounts,
  busy,
  onAction,
  onClose,
}: Props) {
  const api = useServerClient();
  const { client, connection } = useServer();
  const styles = useStyles(createStyles);
  const { colors } = useTheme();
  const [description, setDescription] = useState<string | null>(null);
  const [detailError, setDetailError] = useState<string | null>(null);

  const bookId = book?.id ?? null;
  useEffect(() => {
    setDescription(null);
    setDetailError(null);
    if (!bookId) return;
    let cancelled = false;
    (async () => {
      try {
        const detail = await api().getBook(bookId);
        if (!cancelled) setDescription(detail.description || '');
      } catch (e) {
        if (!cancelled) setDetailError(errorText(e));
      }
    })();
    return () => { cancelled = true; };
  }, [api, bookId]);

  if (!book) return null;

  const actions = availableActions(book, phone, !!cooling || book.status === 'cooldown');
  const owners = accounts.filter((a) => book.accounts.includes(a.id)).map((a) => a.name);
  // Older servers don't send it.
  const otherDevices = (book.wantedBy ?? [])
    .filter((device) => device.deviceId !== connection?.deviceId)
    .map((device) => device.name);
  const series = book.series
    ? `${book.series}${book.seriesSequence ? ` #${book.seriesSequence}` : ''}`
    : null;

  const facts: [string, string | null][] = [
    ['Length', formatLength(book.lengthMinutes) || null],
    ['Series', series],
    ['Narrated by', book.narrators.length ? book.narrators.join(', ') : null],
    ['Store', sourceDisplay(book.provider).name + (book.plusCatalog ? ' · Plus catalogue' : '')],
    ['Account', owners.length ? owners.join(', ') : null],
    ['Also wanted by', otherDevices.length ? otherDevices.join(', ') : null],
    ['Released', formatDate(book.releaseDate) || null],
    ['Purchased', formatDate(book.purchaseDate) || null],
    ['On server since', book.downloadedAt ? formatDateTime(book.downloadedAt) : null],
    ['Format', book.format ? book.format.toUpperCase() : null],
  ];

  return (
    <BottomSheet visible title={book.title} subtitle={book.subtitle ?? undefined} onClose={onClose}>
      <ScrollView contentContainerStyle={styles.content}>
        <View style={styles.top}>
          <View style={styles.cover}>
            <Ionicons name="book-outline" size={32} color={colors.textSecondary} />
            {!!client && !!book.coverUrl && (
              <Image source={client.coverSource(book.id)} style={styles.coverImage} resizeMode="cover" />
            )}
          </View>
          <View style={styles.topText}>
            <Text style={styles.authors}>{book.authors.join(', ') || 'Unknown author'}</Text>
            <View style={styles.chips}>
              <StatusChip meta={BOOK_STATUS_META[book.status]} />
              <StatusChip meta={PHONE_STATE_META[phone]} />
            </View>
          </View>
        </View>

        {book.status === 'failed' && !!book.lastError && (
          <Banner tone="error" title="The server's last attempt failed">{book.lastError}</Banner>
        )}
        {!!cooling && (
          <Banner tone="warning" title="Licence cooldown">
            {`${cooling.name} is cooling down until ${formatDateTime(cooling.cooldownUntil)}. `
              + 'Licence requests for this account resume after that.'}
          </Banner>
        )}
        {book.status === 'excluded' && (
          <Banner tone="info" title="Audible Plus title">
            Plus catalogue titles are not downloaded automatically. You can still get this one by hand.
          </Banner>
        )}

        <View style={styles.actions}>
          {busy ? (
            <ActivityIndicator color={colors.accent} />
          ) : (
            actions.map((action, index) => (
              <Button
                key={action}
                title={ACTION_LABELS[action]}
                onPress={() => onAction(book, action)}
                variant={index === 0 && action !== 'remove' ? 'filled' : 'outlined'}
                state={action === 'remove' ? 'error' : action === 'force' || action === 'forceBoth' ? 'warning' : 'primary'}
              />
            ))
          )}
        </View>

        <View style={styles.facts}>
          {facts.filter(([, value]) => !!value).map(([label, value]) => (
            <View key={label} style={styles.fact}>
              <Text style={styles.factLabel}>{label}</Text>
              <Text style={styles.factValue}>{value}</Text>
            </View>
          ))}
        </View>

        {description === null && !detailError && <ActivityIndicator color={colors.textSecondary} />}
        {!!description && <Text style={styles.description}>{stripHtml(description)}</Text>}
        {!!detailError && <Text style={styles.caption}>Could not load the description: {detailError}</Text>}
      </ScrollView>
    </BottomSheet>
  );
}

/** Store descriptions arrive as HTML fragments. */
function stripHtml(html: string): string {
  return html
    .replace(/<br\s*\/?>/gi, '\n')
    .replace(/<\/p>/gi, '\n\n')
    .replace(/<[^>]+>/g, '')
    .replace(/&amp;/g, '&')
    .replace(/&quot;/g, '"')
    .replace(/&#39;/g, "'")
    .replace(/&lt;/g, '<')
    .replace(/&gt;/g, '>')
    .replace(/&nbsp;/g, ' ')
    .replace(/\n{3,}/g, '\n\n')
    .trim();
}

const createStyles = (theme: Theme) => ({
  content: { gap: theme.spacing.md, paddingBottom: theme.spacing.md },
  top: { flexDirection: 'row' as const, gap: theme.spacing.md },
  cover: {
    width: theme.spacing.xl * 3,
    height: theme.spacing.xl * 3,
    borderRadius: 4,
    backgroundColor: theme.colors.backgroundSecondary,
    justifyContent: 'center' as const,
    alignItems: 'center' as const,
    overflow: 'hidden' as const,
  },
  coverImage: { position: 'absolute' as const, top: 0, left: 0, right: 0, bottom: 0 },
  topText: { flex: 1, gap: theme.spacing.sm },
  authors: { ...theme.typography.body },
  chips: { gap: theme.spacing.xs },
  actions: { gap: theme.spacing.sm },
  facts: {
    backgroundColor: theme.colors.backgroundSecondary,
    borderRadius: 8,
    borderWidth: 1,
    borderColor: theme.colors.border,
    padding: theme.spacing.md,
    gap: theme.spacing.sm,
  },
  fact: { flexDirection: 'row' as const, gap: theme.spacing.md },
  factLabel: { ...theme.typography.caption, width: theme.spacing.xl * 4 },
  factValue: { ...theme.typography.caption, color: theme.colors.textPrimary, flex: 1 },
  description: { ...theme.typography.caption, color: theme.colors.textPrimary },
  caption: { ...theme.typography.caption },
});
