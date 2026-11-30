/**
 * Library tab while connected: the server's library, live (`GET /books`, paged), with
 * two states per book — what the server has and what this phone has — and the actions
 * that move a book between them. Nothing here is mirrored into the phone DB.
 */
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  View,
  Text,
  FlatList,
  TextInput,
  TouchableOpacity,
  RefreshControl,
  ActivityIndicator,
  Image,
  ScrollView,
  Alert,
} from 'react-native';
import { SafeAreaView } from 'react-native-safe-area-context';
import { useFocusEffect } from '@react-navigation/native';
import { Ionicons } from '@expo/vector-icons';
import OptionSheet, { type Option } from '../../components/server/OptionSheet';
import ServerBookSheet from '../../components/server/ServerBookSheet';
import ServerOffline from '../../components/server/ServerOffline';
import StatusChip from '../../components/server/StatusChip';
import {
  ACTION_ICONS,
  ACTION_LABELS,
  availableActions,
  coolingAccount,
  quickAction,
  type BookAction,
} from '../../components/server/bookActions';
import {
  BOOK_STATUS_META,
  FILTERABLE_STATUSES,
  IN_FLIGHT_STATUSES,
  PHONE_STATE_META,
  confirmForceDownload,
  errorText,
  formatDateTime,
  formatLength,
  isServerApiError,
  serverLabel,
  useServerClient,
} from '../../components/server/serverUi';
import { useStyles } from '../../hooks/useStyles';
import type { Theme } from '../../hooks/useStyles';
import { useTheme } from '../../styles/theme';
import { sourceDisplay } from '../../services/providers/registry';
import { useServer } from '../../services/server/ServerContext';
import {
  cancelWant,
  downloadToPhone,
  getOnServer,
  removeFromPhone as removeBookFromPhone,
  serverThenPhone,
} from '../../services/server/actions';
import { getPhoneStates, type PhoneState } from '../../services/server/phoneState';
import { subscribeToReconcile } from '../../services/reconcile';
import type {
  AccountView,
  DeviceWant,
  BookSort,
  BookStatus,
  BookView,
  ServerProviderId,
} from '../../services/server/types';

const PAGE_SIZE = 50;
const SEARCH_DEBOUNCE_MS = 350;
/** While the server or the phone is working on a visible book, re-read states this often. */
const POLL_MS = 5_000;

type SortKey = 'added' | 'title' | 'author' | 'purchased' | 'released';
const SORTS: Record<SortKey, { sort: BookSort; dir: 'asc' | 'desc'; label: string }> = {
  added: { sort: 'added', dir: 'desc', label: 'Recently added' },
  title: { sort: 'title', dir: 'asc', label: 'Title (A–Z)' },
  author: { sort: 'author', dir: 'asc', label: 'Author (A–Z)' },
  purchased: { sort: 'purchased', dir: 'desc', label: 'Purchase date (newest)' },
  released: { sort: 'released', dir: 'desc', label: 'Release date (newest)' },
};

const ALL = 'all' as const;
type Filters = {
  provider: ServerProviderId | typeof ALL;
  account: string;
  status: BookStatus | typeof ALL;
  sort: SortKey;
};
const DEFAULT_FILTERS: Filters = { provider: ALL, account: ALL, status: ALL, sort: 'added' };

type Sheet = 'sort' | 'provider' | 'account' | 'status' | null;

export default function ServerLibraryScreen() {
  const styles = useStyles(createStyles);
  const { colors } = useTheme();
  const { connection, client, revoked } = useServer();
  const api = useServerClient();
  const name = serverLabel(connection);

  const [searchInput, setSearchInput] = useState('');
  const [search, setSearch] = useState('');
  const [filters, setFilters] = useState<Filters>(DEFAULT_FILTERS);
  const [sheet, setSheet] = useState<Sheet>(null);

  const [books, setBooks] = useState<BookView[]>([]);
  const [total, setTotal] = useState(0);
  const [page, setPage] = useState(0);
  const [initialLoading, setInitialLoading] = useState(true);
  const [loadingMore, setLoadingMore] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const [accounts, setAccounts] = useState<AccountView[]>([]);
  const [phoneStates, setPhoneStates] = useState<Record<string, PhoneState>>({});
  const [busyIds, setBusyIds] = useState<Set<string>>(new Set());
  const [selection, setSelection] = useState<Set<string> | null>(null);
  const [bulkBusy, setBulkBusy] = useState(false);
  const [detailId, setDetailId] = useState<string | null>(null);
  const [focused, setFocused] = useState(false);

  /** Bumped by every new query, so a slow response for an old one is dropped. */
  const requestId = useRef(0);
  /** The list as of the last render, for timers and focus callbacks. */
  const booksRef = useRef<BookView[]>([]);
  booksRef.current = books;

  useEffect(() => {
    const timer = setTimeout(() => setSearch(searchInput.trim()), SEARCH_DEBOUNCE_MS);
    return () => clearTimeout(timer);
  }, [searchInput]);

  const query = useMemo(() => ({
    pageSize: PAGE_SIZE,
    search: search || undefined,
    provider: filters.provider === ALL ? undefined : filters.provider,
    account: filters.account === ALL ? undefined : filters.account,
    status: filters.status === ALL ? undefined : [filters.status],
    sort: SORTS[filters.sort].sort,
    dir: SORTS[filters.sort].dir,
  }), [search, filters]);

  /** This device's wants, for "waiting for server"; the last known list if the server is away. */
  const wantsRef = useRef<DeviceWant[]>([]);

  const refreshPhoneStates = useCallback(async (ids: string[]) => {
    if (ids.length === 0) return;
    try {
      wantsRef.current = await api().getWants();
    } catch (e) {
      console.warn('[ServerLibrary] Could not read wants:', e);
    }
    try {
      const states = getPhoneStates(ids, wantsRef.current);
      setPhoneStates((prev) => {
        const next = { ...prev };
        states.forEach((value, id) => { next[id] = value.state; });
        return next;
      });
    } catch (e) {
      console.warn('[ServerLibrary] Could not read phone states:', e);
    }
  }, [api]);

  /** Page 1 of the current query, replacing the list. */
  const loadFirstPage = useCallback(async () => {
    const id = ++requestId.current;
    try {
      const result = await api().listBooks({ ...query, page: 1 });
      if (id !== requestId.current) return;
      setBooks(result.items);
      setTotal(result.total);
      setPage(1);
      setError(null);
      refreshPhoneStates(result.items.map((b) => b.id));
    } catch (e) {
      if (id === requestId.current) setError(errorText(e));
    } finally {
      if (id === requestId.current) setInitialLoading(false);
    }
  }, [api, query, refreshPhoneStates]);

  const loadAccounts = useCallback(async () => {
    try {
      setAccounts(await api().listAccounts());
    } catch (e) {
      // The library still works without them; only the filters and cooldown hints need them.
      console.warn('[ServerLibrary] Could not load accounts:', e);
    }
  }, [api]);

  useEffect(() => {
    setInitialLoading(true);
    loadFirstPage();
  }, [loadFirstPage]);

  useFocusEffect(
    useCallback(() => {
      setFocused(true);
      loadAccounts();
      // Coming back from elsewhere (Downloads, a finished phone download): refresh what's shown.
      refreshPhoneStates(booksRef.current.map((b) => b.id));
      return () => setFocused(false);
    }, [loadAccounts, refreshPhoneStates]),
  );

  // A download folder reconcile linked or cleared books: their phone state changed.
  useEffect(
    () => subscribeToReconcile(() => refreshPhoneStates(booksRef.current.map((b) => b.id))),
    [refreshPhoneStates],
  );

  const loadMore = async () => {
    if (loadingMore || initialLoading || error || books.length >= total) return;
    const id = requestId.current;
    setLoadingMore(true);
    try {
      const next = page + 1;
      const result = await api().listBooks({ ...query, page: next });
      if (id !== requestId.current) return;
      setBooks((prev) => {
        const seen = new Set(prev.map((b) => b.id));
        return [...prev, ...result.items.filter((b) => !seen.has(b.id))];
      });
      setTotal(result.total);
      setPage(next);
      refreshPhoneStates(result.items.map((b) => b.id));
    } catch (e) {
      console.warn('[ServerLibrary] Could not load more:', e);
    } finally {
      setLoadingMore(false);
    }
  };

  const onRefresh = async () => {
    setRefreshing(true);
    await Promise.all([loadFirstPage(), loadAccounts()]);
    setRefreshing(false);
  };

  const patchBooks = (updated: BookView[]) => {
    if (updated.length === 0) return;
    const byId = new Map(updated.map((b) => [b.id, b]));
    setBooks((prev) => prev.map((b) => byId.get(b.id) ?? b));
  };

  const refreshBook = async (id: string) => {
    try {
      patchBooks([await api().getBook(id)]);
    } catch (e) {
      console.warn('[ServerLibrary] Could not refresh book:', e);
    }
    refreshPhoneStates([id]);
  };

  // Poll while anything visible is in flight on either side.
  const inFlightIds = useMemo(
    () => books
      .filter((b) => IN_FLIGHT_STATUSES.includes(b.status)
        || phoneStates[b.id] === 'downloading'
        || phoneStates[b.id] === 'waiting_for_server')
      .map((b) => b.id),
    [books, phoneStates],
  );
  const inFlightKey = inFlightIds.join(',');

  useEffect(() => {
    // A revoked device gets nothing but refusals until it is paired again.
    if (!focused || !inFlightKey || revoked) return;
    const timer = setInterval(async () => {
      try {
        const active = await api().listBooks({ status: IN_FLIGHT_STATUSES, pageSize: 500, page: 1 });
        const activeIds = new Set(active.items.map((b) => b.id));
        patchBooks(active.items);
        // Books that left the in-flight set finished (or failed): read them individually.
        const settled = booksRef.current.filter(
          (b) => IN_FLIGHT_STATUSES.includes(b.status) && !activeIds.has(b.id),
        );
        const fresh = await Promise.all(settled.map((b) => api().getBook(b.id).catch(() => null)));
        patchBooks(fresh.filter((b): b is NonNullable<typeof b> => b !== null));
      } catch (e) {
        console.warn('[ServerLibrary] Poll failed:', e);
      }
      refreshPhoneStates(inFlightKey.split(','));
    }, POLL_MS);
    return () => clearInterval(timer);
  }, [focused, inFlightKey, revoked, refreshPhoneStates]);

  // ---- actions ------------------------------------------------------------------------

  const setBusy = (id: string, busy: boolean) =>
    setBusyIds((prev) => {
      const next = new Set(prev);
      if (busy) next.add(id);
      else next.delete(id);
      return next;
    });

  const isCooldownError = (e: unknown) => isServerApiError(e) && e.error === 'account_cooldown';

  const removeFromPhone = (book: BookView) =>
    new Promise<void>((resolve) => {
      Alert.alert(
        'Remove from phone?',
        `Deletes "${book.title}" from this phone. The server's copy is not touched, so you can download it again.`,
        [
          { text: 'Cancel', style: 'cancel', onPress: () => resolve() },
          {
            text: 'Remove',
            style: 'destructive',
            onPress: async () => {
              try {
                const { fileDeleted } = await removeBookFromPhone(book.id);
                if (!fileDeleted) {
                  Alert.alert(
                    'File not deleted',
                    'The download record was cleared, but the file could not be deleted. You may need to delete it by hand.',
                  );
                }
              } catch (e) {
                Alert.alert('Could not remove the book', errorText(e));
              }
              resolve();
            },
          },
        ],
        { cancelable: true, onDismiss: () => resolve() },
      );
    });

  const runAction = async (book: BookView, action: BookAction) => {
    setBusy(book.id, true);
    try {
      switch (action) {
        case 'server':
          try {
            await getOnServer(book.id);
          } catch (e) {
            if (!isCooldownError(e)) throw e;
            if (await confirmForceDownload(errorText(e))) await getOnServer(book.id, true);
          }
          break;
        case 'force':
        case 'forceBoth': {
          const cooling = coolingAccount(book, accounts, Date.now());
          const context = cooling?.cooldownUntil
            ? `This account is cooling down until ${formatDateTime(cooling.cooldownUntil)}.`
            : null;
          if (!(await confirmForceDownload(context))) break;
          if (action === 'force') await getOnServer(book.id, true);
          else await serverThenPhone(book.id, true);
          break;
        }
        case 'phone':
          if ((await downloadToPhone(book.id, book)) === 'linked_existing') {
            Alert.alert(
              'Already on this phone',
              `"${book.title}" was already in the download folder, so it was linked instead of downloaded again.`,
            );
          }
          break;
        case 'both':
          try {
            await serverThenPhone(book.id);
          } catch (e) {
            if (!isCooldownError(e)) throw e;
            if (await confirmForceDownload(errorText(e))) await serverThenPhone(book.id, true);
          }
          break;
        case 'stopWaiting':
          await cancelWant(book.id);
          break;
        case 'remove':
          await removeFromPhone(book);
          break;
      }
    } catch (e) {
      Alert.alert(`${ACTION_LABELS[action]} failed`, errorText(e));
    } finally {
      setBusy(book.id, false);
      refreshBook(book.id);
    }
  };

  // ---- selection ----------------------------------------------------------------------

  const toggleSelected = (id: string) =>
    setSelection((prev) => {
      const next = new Set(prev ?? []);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });

  const runBulk = async (kind: 'server' | 'both') => {
    if (!selection || selection.size === 0) return;
    const ids = [...selection];
    setBulkBusy(true);
    try {
      if (kind === 'server') {
        const result = await api().downloadBooks(ids);
        const skipped = result.skipped.length > 0
          ? `\n\nSkipped ${result.skipped.length}:\n${result.skipped
            .slice(0, 5)
            .map((s) => `• ${books.find((b) => b.id === s.id)?.title ?? s.id}: ${s.reason}`)
            .join('\n')}${result.skipped.length > 5 ? '\n…' : ''}`
          : '';
        Alert.alert(
          'Queued on the server',
          `${result.queued} ${result.queued === 1 ? 'book' : 'books'} queued. They still wait for the daily licence limit.${skipped}`,
        );
      } else {
        const failures: string[] = [];
        for (const id of ids) {
          try {
            await serverThenPhone(id);
          } catch (e) {
            const title = books.find((b) => b.id === id)?.title ?? id;
            failures.push(`• ${title}: ${isCooldownError(e) ? 'account cooling down' : errorText(e)}`);
          }
        }
        const done = ids.length - failures.length;
        Alert.alert(
          failures.length ? 'Some books were not queued' : 'Queued for server and phone',
          `${done} of ${ids.length} queued. This phone downloads each one once the server has it.`
            + (failures.length ? `\n\n${failures.slice(0, 5).join('\n')}${failures.length > 5 ? '\n…' : ''}` : ''),
        );
      }
      setSelection(null);
    } catch (e) {
      Alert.alert('Could not queue the books', errorText(e));
    } finally {
      setBulkBusy(false);
      loadFirstPage();
    }
  };

  // ---- filters ------------------------------------------------------------------------

  const providerOptions: Option<Filters['provider']>[] = [
    { value: ALL, label: 'All stores' },
    ...[...new Set(accounts.map((a) => a.provider))].map((id) => ({
      value: id,
      label: sourceDisplay(id).name,
    })),
  ];
  const accountOptions: Option<string>[] = [
    { value: ALL, label: 'All accounts' },
    ...accounts.map((a) => ({ value: a.id, label: a.name, description: sourceDisplay(a.provider).name })),
  ];
  const statusOptions: Option<Filters['status']>[] = [
    { value: ALL, label: 'Any server state' },
    ...FILTERABLE_STATUSES.map((s) => ({ value: s, label: BOOK_STATUS_META[s].label })),
  ];
  const sortOptions: Option<SortKey>[] = (Object.keys(SORTS) as SortKey[]).map((key) => ({
    value: key,
    label: SORTS[key].label,
  }));

  const filterActive = filters.provider !== ALL || filters.account !== ALL || filters.status !== ALL;
  const chips: { key: Exclude<Sheet, null>; label: string; active: boolean }[] = [
    { key: 'sort', label: SORTS[filters.sort].label, active: filters.sort !== 'added' },
    {
      key: 'provider',
      label: filters.provider === ALL ? 'Store' : sourceDisplay(filters.provider).name,
      active: filters.provider !== ALL,
    },
    {
      key: 'account',
      label: filters.account === ALL ? 'Account' : accounts.find((a) => a.id === filters.account)?.name ?? 'Account',
      active: filters.account !== ALL,
    },
    {
      key: 'status',
      label: filters.status === ALL ? 'Server state' : BOOK_STATUS_META[filters.status].label,
      active: filters.status !== ALL,
    },
  ];

  // ---- rendering ----------------------------------------------------------------------

  const now = Date.now();
  const phoneOf = (id: string): PhoneState => phoneStates[id] ?? 'not_on_phone';

  const renderItem = ({ item }: { item: BookView }) => {
    const phone = phoneOf(item.id);
    const cooling = !!coolingAccount(item, accounts, now) || item.status === 'cooldown';
    const actions = availableActions(item, phone, cooling);
    const quick = quickAction(actions);
    const busy = busyIds.has(item.id);
    const selected = selection?.has(item.id) ?? false;
    const series = item.series ? `${item.series}${item.seriesSequence ? ` #${item.seriesSequence}` : ''}` : null;

    return (
      <TouchableOpacity
        style={[styles.item, selected && styles.itemSelected]}
        onPress={() => (selection ? toggleSelected(item.id) : setDetailId(item.id))}
        onLongPress={() => (selection ? toggleSelected(item.id) : setSelection(new Set([item.id])))}
        accessibilityLabel={item.title}
        accessibilityState={selection ? { selected } : undefined}
      >
        <View style={styles.itemRow}>
          {!!selection && (
            <View style={[styles.check, selected && styles.checkOn]}>
              {selected && <Ionicons name="checkmark" size={16} color={colors.background} />}
            </View>
          )}
          <View style={styles.cover}>
            <Ionicons name="book-outline" size={28} color={colors.textSecondary} />
            {!!client && !!item.coverUrl && (
              <Image source={client.coverSource(item.id)} style={styles.coverImage} resizeMode="cover" />
            )}
          </View>
          <View style={styles.itemContent}>
            <Text style={styles.title} numberOfLines={2}>{item.title}</Text>
            <Text style={styles.author} numberOfLines={1}>
              {item.authors.length ? item.authors.join(', ') : 'Unknown author'}
            </Text>
            {!!series && <Text style={styles.series} numberOfLines={1}>{series}</Text>}
            <View style={styles.chips}>
              <StatusChip meta={BOOK_STATUS_META[item.status]} />
              <StatusChip meta={PHONE_STATE_META[phone]} />
            </View>
            {!!item.lengthMinutes && <Text style={styles.duration}>{formatLength(item.lengthMinutes)}</Text>}
          </View>
          {!selection && (busy ? (
            <View style={styles.quickButton}>
              <ActivityIndicator size="small" color={colors.accent} />
            </View>
          ) : quick && (
            <TouchableOpacity
              style={styles.quickButton}
              onPress={() => runAction(item, quick)}
              accessibilityLabel={`${ACTION_LABELS[quick]}: ${item.title}`}
            >
              <Ionicons
                name={ACTION_ICONS[quick] as keyof typeof Ionicons.glyphMap}
                size={22}
                color={colors.accent}
              />
            </TouchableOpacity>
          ))}
        </View>
      </TouchableOpacity>
    );
  };

  const detailBook = detailId ? books.find((b) => b.id === detailId) ?? null : null;

  let content: React.ReactNode;
  if (initialLoading && books.length === 0) {
    content = <ActivityIndicator style={styles.spinner} color={colors.accent} />;
  } else if (error && books.length === 0) {
    content = (
      <ServerOffline
        serverName={name}
        detail={error}
        onRetry={() => {
          setInitialLoading(true);
          loadFirstPage();
        }}
        retrying={initialLoading}
      />
    );
  } else {
    content = (
      <FlatList
        data={books}
        keyExtractor={(b) => b.id}
        renderItem={renderItem}
        contentContainerStyle={styles.list}
        ItemSeparatorComponent={() => <View style={styles.separator} />}
        onEndReached={loadMore}
        onEndReachedThreshold={0.5}
        refreshControl={<RefreshControl refreshing={refreshing} onRefresh={onRefresh} tintColor={colors.accent} />}
        ListHeaderComponent={error ? (
          <TouchableOpacity style={styles.staleBar} onPress={onRefresh}>
            <Ionicons name="cloud-offline-outline" size={16} color={colors.warning} />
            <Text style={styles.staleText}>Can't reach {name} — showing what was loaded. Tap to retry.</Text>
          </TouchableOpacity>
        ) : null}
        ListFooterComponent={loadingMore ? <ActivityIndicator style={styles.footer} color={colors.accent} /> : null}
        ListEmptyComponent={
          <View style={styles.empty}>
            <Ionicons name="library-outline" size={48} color={colors.textSecondary} />
            <Text style={styles.emptyTitle}>
              {search || filterActive ? 'No books match' : 'No books on the server yet'}
            </Text>
            <Text style={styles.emptyText}>
              {search || filterActive
                ? 'Try another search or clear the filters.'
                : 'Add a store account on the Accounts tab; the server syncs its library.'}
            </Text>
          </View>
        }
      />
    );
  }

  return (
    <SafeAreaView style={styles.container} edges={['top', 'left', 'right']}>
      <View style={styles.header}>
        <View style={styles.headerTitleRow}>
          <View style={styles.headerText}>
            <Text style={styles.headerTitle}>Library</Text>
            <Text style={styles.headerSubtitle} numberOfLines={1}>
              {`${total} ${total === 1 ? 'book' : 'books'} on ${name}`}
            </Text>
          </View>
          <TouchableOpacity
            style={[styles.headerButton, !!selection && styles.headerButtonActive]}
            onPress={() => setSelection(selection ? null : new Set())}
            accessibilityLabel={selection ? 'Cancel selection' : 'Select books'}
          >
            <Ionicons
              name={selection ? 'close' : 'checkbox-outline'}
              size={22}
              color={selection ? colors.accent : colors.textPrimary}
            />
          </TouchableOpacity>
        </View>

        <View style={styles.searchContainer}>
          <Ionicons name="search" size={18} color={colors.textSecondary} style={styles.searchIcon} />
          <TextInput
            style={styles.searchInput}
            value={searchInput}
            onChangeText={setSearchInput}
            placeholder="Search title, author, series"
            placeholderTextColor={colors.textSecondary}
            autoCorrect={false}
            returnKeyType="search"
          />
          {!!searchInput && (
            <TouchableOpacity onPress={() => setSearchInput('')} accessibilityLabel="Clear search">
              <Ionicons name="close-circle" size={18} color={colors.textSecondary} />
            </TouchableOpacity>
          )}
        </View>

        <ScrollView horizontal showsHorizontalScrollIndicator={false} contentContainerStyle={styles.chipRow}>
          {chips.map((chip) => (
            <TouchableOpacity
              key={chip.key}
              style={[styles.filterChip, chip.active && styles.filterChipActive]}
              onPress={() => setSheet(chip.key)}
            >
              {chip.key === 'sort' && (
                <Ionicons name="swap-vertical" size={14} color={chip.active ? colors.accent : colors.textSecondary} />
              )}
              <Text style={[styles.filterChipText, chip.active && styles.filterChipTextActive]}>{chip.label}</Text>
              <Ionicons name="chevron-down" size={14} color={chip.active ? colors.accent : colors.textSecondary} />
            </TouchableOpacity>
          ))}
          {filterActive && (
            <TouchableOpacity
              style={styles.filterChip}
              onPress={() => setFilters((f) => ({ ...DEFAULT_FILTERS, sort: f.sort }))}
            >
              <Text style={styles.filterChipText}>Clear</Text>
            </TouchableOpacity>
          )}
        </ScrollView>
      </View>

      {!!selection && (
        <View style={styles.batchBar}>
          <Text style={styles.batchBarText}>{selection.size} selected</Text>
          <View style={styles.batchBarButtons}>
            <TouchableOpacity
              style={[styles.batchButtonSecondary, (selection.size === 0 || bulkBusy) && styles.disabled]}
              disabled={selection.size === 0 || bulkBusy}
              onPress={() => runBulk('server')}
            >
              <Text style={styles.batchButtonSecondaryText}>Get on server</Text>
            </TouchableOpacity>
            <TouchableOpacity
              style={[styles.batchButton, (selection.size === 0 || bulkBusy) && styles.disabled]}
              disabled={selection.size === 0 || bulkBusy}
              onPress={() => runBulk('both')}
            >
              {bulkBusy
                ? <ActivityIndicator size="small" color={colors.background} />
                : <Text style={styles.batchButtonText}>Server + phone</Text>}
            </TouchableOpacity>
          </View>
        </View>
      )}

      {content}

      <OptionSheet
        visible={sheet === 'sort'}
        title="Sort by"
        options={sortOptions}
        selected={filters.sort}
        onSelect={(sort) => setFilters((f) => ({ ...f, sort }))}
        onClose={() => setSheet(null)}
      />
      <OptionSheet
        visible={sheet === 'provider'}
        title="Store"
        options={providerOptions}
        selected={filters.provider}
        onSelect={(provider) => setFilters((f) => ({ ...f, provider }))}
        onClose={() => setSheet(null)}
      />
      <OptionSheet
        visible={sheet === 'account'}
        title="Account"
        options={accountOptions}
        selected={filters.account}
        onSelect={(account) => setFilters((f) => ({ ...f, account }))}
        onClose={() => setSheet(null)}
      />
      <OptionSheet
        visible={sheet === 'status'}
        title="Server state"
        options={statusOptions}
        selected={filters.status}
        onSelect={(status) => setFilters((f) => ({ ...f, status }))}
        onClose={() => setSheet(null)}
      />

      <ServerBookSheet
        book={detailBook}
        phone={detailBook ? phoneOf(detailBook.id) : 'not_on_phone'}
        cooling={detailBook ? coolingAccount(detailBook, accounts, now) : undefined}
        accounts={accounts}
        busy={!!detailBook && busyIds.has(detailBook.id)}
        onAction={runAction}
        onClose={() => setDetailId(null)}
      />
    </SafeAreaView>
  );
}

const createStyles = (theme: Theme) => ({
  container: { flex: 1, backgroundColor: theme.colors.background },
  header: {
    padding: theme.spacing.lg,
    paddingBottom: theme.spacing.sm,
    borderBottomWidth: 1,
    borderBottomColor: theme.colors.border,
  },
  headerTitleRow: {
    flexDirection: 'row' as const,
    justifyContent: 'space-between' as const,
    alignItems: 'center' as const,
    marginBottom: theme.spacing.md,
  },
  headerText: { flex: 1 },
  headerTitle: { ...theme.typography.title },
  headerSubtitle: { ...theme.typography.caption },
  headerButton: {
    padding: theme.spacing.xs,
    paddingHorizontal: theme.spacing.sm,
    borderRadius: 8,
    borderWidth: 1,
    borderColor: 'transparent',
  },
  headerButtonActive: {
    borderColor: theme.colors.accent,
    backgroundColor: theme.colors.accent + '20',
  },
  searchContainer: {
    flexDirection: 'row' as const,
    alignItems: 'center' as const,
    backgroundColor: theme.colors.backgroundSecondary,
    borderRadius: 8,
    paddingHorizontal: theme.spacing.md,
    marginBottom: theme.spacing.sm,
    borderWidth: 1,
    borderColor: theme.colors.border,
  },
  searchIcon: { marginRight: theme.spacing.sm },
  searchInput: {
    flex: 1,
    ...theme.typography.body,
    color: theme.colors.textPrimary,
    paddingVertical: theme.spacing.sm,
  },
  chipRow: { gap: theme.spacing.sm, paddingVertical: theme.spacing.xs },
  filterChip: {
    flexDirection: 'row' as const,
    alignItems: 'center' as const,
    gap: theme.spacing.xs,
    paddingHorizontal: theme.spacing.md,
    paddingVertical: theme.spacing.xs,
    borderRadius: 16,
    borderWidth: 1,
    borderColor: theme.colors.border,
    backgroundColor: theme.colors.backgroundSecondary,
  },
  filterChipActive: {
    borderColor: theme.colors.accent,
    backgroundColor: theme.colors.accent + '20',
  },
  filterChipText: { ...theme.typography.caption },
  filterChipTextActive: { color: theme.colors.accent, fontWeight: '600' as const },
  batchBar: {
    flexDirection: 'row' as const,
    justifyContent: 'space-between' as const,
    alignItems: 'center' as const,
    paddingHorizontal: theme.spacing.md,
    paddingVertical: theme.spacing.sm,
    backgroundColor: theme.colors.backgroundSecondary,
    borderBottomWidth: 1,
    borderBottomColor: theme.colors.border,
    gap: theme.spacing.sm,
  },
  batchBarText: { ...theme.typography.body, fontWeight: '600' as const },
  batchBarButtons: { flexDirection: 'row' as const, gap: theme.spacing.sm },
  batchButtonSecondary: {
    paddingHorizontal: theme.spacing.md,
    paddingVertical: theme.spacing.sm,
    borderRadius: 6,
    borderWidth: 1,
    borderColor: theme.colors.accent,
  },
  batchButtonSecondaryText: { ...theme.typography.caption, color: theme.colors.accent, fontWeight: '600' as const },
  batchButton: {
    paddingHorizontal: theme.spacing.md,
    paddingVertical: theme.spacing.sm,
    borderRadius: 6,
    backgroundColor: theme.colors.accent,
  },
  batchButtonText: { ...theme.typography.caption, color: theme.colors.background, fontWeight: '700' as const },
  disabled: { opacity: 0.4 },
  spinner: { marginTop: theme.spacing.xl },
  list: { padding: theme.spacing.md, flexGrow: 1 },
  separator: { height: theme.spacing.sm },
  footer: { paddingVertical: theme.spacing.md },
  staleBar: {
    flexDirection: 'row' as const,
    alignItems: 'center' as const,
    gap: theme.spacing.sm,
    padding: theme.spacing.sm,
    marginBottom: theme.spacing.sm,
    borderRadius: 8,
    borderWidth: 1,
    borderColor: theme.colors.warning,
  },
  staleText: { ...theme.typography.caption, flex: 1 },
  item: {
    backgroundColor: theme.colors.backgroundSecondary,
    borderRadius: 8,
    padding: theme.spacing.md,
    borderWidth: 1,
    borderColor: theme.colors.border,
  },
  itemSelected: {
    borderColor: theme.colors.accent,
    backgroundColor: theme.colors.accent + '20',
  },
  itemRow: { flexDirection: 'row' as const, gap: theme.spacing.md },
  check: {
    width: theme.spacing.lg,
    height: theme.spacing.lg,
    borderRadius: theme.spacing.lg / 2,
    borderWidth: 2,
    borderColor: theme.colors.border,
    alignSelf: 'center' as const,
    justifyContent: 'center' as const,
    alignItems: 'center' as const,
  },
  checkOn: { backgroundColor: theme.colors.accent, borderColor: theme.colors.accent },
  cover: {
    width: theme.spacing.xl * 2.5,
    height: theme.spacing.xl * 2.5,
    borderRadius: 4,
    backgroundColor: theme.colors.background,
    justifyContent: 'center' as const,
    alignItems: 'center' as const,
    overflow: 'hidden' as const,
  },
  coverImage: { position: 'absolute' as const, top: 0, left: 0, right: 0, bottom: 0 },
  itemContent: { flex: 1, gap: theme.spacing.xs },
  title: { ...theme.typography.body, fontWeight: '600' as const },
  author: { ...theme.typography.caption },
  series: { ...theme.typography.caption, color: theme.colors.accent, fontStyle: 'italic' as const },
  chips: { flexDirection: 'row' as const, flexWrap: 'wrap' as const, gap: theme.spacing.xs },
  duration: { ...theme.typography.caption, fontFamily: theme.typography.mono.fontFamily },
  quickButton: {
    width: theme.spacing.xl + theme.spacing.sm,
    height: theme.spacing.xl + theme.spacing.sm,
    borderRadius: (theme.spacing.xl + theme.spacing.sm) / 2,
    borderWidth: 1,
    borderColor: theme.colors.accent,
    justifyContent: 'center' as const,
    alignItems: 'center' as const,
    alignSelf: 'center' as const,
  },
  empty: {
    flex: 1,
    justifyContent: 'center' as const,
    alignItems: 'center' as const,
    padding: theme.spacing.lg,
    gap: theme.spacing.sm,
  },
  emptyTitle: { ...theme.typography.subtitle, marginTop: theme.spacing.md },
  emptyText: { ...theme.typography.caption, textAlign: 'center' as const },
});
