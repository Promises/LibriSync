/**
 * Settings → Storage → Download folder scan: everything the last scan of the download
 * folder found, list by list — books it linked, books no longer found, files it couldn't
 * place — with the details of each in a sheet. The scan itself is the reconcile
 * (`src/services/reconcile.ts`); this screen reads what the last run saved, whichever
 * started it (this screen, Settings, or the daily background check).
 */
import React, { useCallback, useMemo, useState } from 'react';
import {
  View,
  Text,
  TouchableOpacity,
  SectionList,
  ScrollView,
  ActivityIndicator,
  Alert,
} from 'react-native';
import { SafeAreaView } from 'react-native-safe-area-context';
import { Ionicons } from '@expo/vector-icons';
import { useFocusEffect } from '@react-navigation/native';
import { useStyles } from '../hooks/useStyles';
import type { Theme } from '../hooks/useStyles';
import { useTheme } from '../styles/theme';
import { copyTextToClipboard } from '../../modules/expo-rust-bridge';
import type { DownloadScan, ScanBook, ScanFile, ScanListName } from '../../modules/expo-rust-bridge';
import Button from '../components/Button';
import BottomSheet from '../components/server/BottomSheet';
import Banner from '../components/server/Banner';
import { formatRelative, useNow } from '../components/server/serverUi';
import { BOOK_SOURCES } from '../services/providers/registry';
import { describeAbort, loadLastScan, runReconcile } from '../services/reconcile';

type Row =
  | { section: 'linked'; item: DownloadScan['linked'][number] }
  | { section: 'missing'; item: DownloadScan['missing'][number] }
  | { section: 'ambiguous'; item: DownloadScan['ambiguous'][number] }
  | { section: 'unmatched'; item: DownloadScan['unmatched'][number] }
  | { section: 'duplicates'; item: DownloadScan['duplicates'][number] }
  | { section: 'unverifiable'; item: DownloadScan['unverifiable'][number] }
  | { section: 'present'; item: DownloadScan['present'][number] };

interface SectionMeta {
  title: string;
  /** One line under the title saying what the list means and what was done. */
  describe: (scan: DownloadScan) => string;
}

/**
 * Whether the scan's missing books were marked not downloaded. Automatic scans only report
 * them (`missingCleared: false`); scans saved before that field existed did clear them.
 */
function missingWereCleared(scan: DownloadScan): boolean {
  return !scan.aborted && scan.missingCleared !== false;
}

/** Display order. "Still in place" starts collapsed: it is usually most of the library. */
const SECTIONS: ScanListName[] = ['linked', 'missing', 'ambiguous', 'unmatched', 'duplicates', 'unverifiable', 'present'];

const SECTION_META: Record<ScanListName, SectionMeta> = {
  linked: {
    title: 'Linked this scan',
    describe: () => 'Found in the folder and marked as downloaded.',
  },
  missing: {
    title: 'No longer found',
    describe: (scan) => {
      if (scan.aborted === 'mass_missing') return 'Not in the folder any more. Not changed yet — see above.';
      if (!missingWereCleared(scan)) {
        return 'Not in the folder any more. This was an automatic check, so they were not changed — tap Scan again to mark them as not downloaded.';
      }
      return 'Not in the folder any more, so marked as not downloaded. Nothing was deleted.';
    },
  },
  ambiguous: {
    title: 'Unclear matches',
    describe: () => 'Each could be more than one book, so it was left alone.',
  },
  unmatched: {
    title: "Didn't match a book",
    describe: (scan) =>
      scan.mode === 'server'
        ? "Not part of any store library on the server (for example a file you added yourself)."
        : 'Not part of any store library on this phone (for example a file you added yourself).',
  },
  duplicates: {
    title: 'Found more than once',
    describe: () => 'The same book in more than one place. Nothing was changed.',
  },
  unverifiable: {
    title: "Couldn't check",
    describe: () => "Saved somewhere LibriSync can't look right now. Left as they are.",
  },
  present: {
    title: 'Still in place',
    describe: () => 'Downloaded books whose files are where they were saved.',
  },
};

const MODE_LABEL: Record<DownloadScan['mode'], string> = {
  standalone: "Matched against the phone's library",
  server: "Matched against the server's library",
  verifyOnly: 'Verify only — the server was unreachable, so no new files were matched',
};

const UNVERIFIABLE_REASON: Record<string, string> = {
  no_access: 'LibriSync no longer has access to where it was saved.',
  storage_unavailable: "The storage it's on isn't available (an SD card taken out?).",
};

function formatBytes(bytes: number): string {
  if (bytes < 0) return '';
  if (bytes < 1024) return `${bytes} B`;
  const units = ['KB', 'MB', 'GB', 'TB'];
  let value = bytes / 1024;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit++;
  }
  return `${value >= 100 ? Math.round(value) : value.toFixed(1)} ${units[unit]}`;
}

function formatDuration(ms: number): string {
  if (ms < 1000) return `${ms} ms`;
  const seconds = ms / 1000;
  if (seconds < 60) return `${seconds.toFixed(1)} s`;
  return `${Math.floor(seconds / 60)} min ${Math.round(seconds % 60)} s`;
}

function formatDateTime(ms: number): string {
  return ms > 0 ? new Date(ms).toLocaleString() : '';
}

function storeName(provider: string | null): string | null {
  if (!provider) return null;
  return BOOK_SOURCES.find((source) => source.id === provider)?.name ?? provider;
}

function seriesLabel(book: ScanBook): string | null {
  if (!book.series) return null;
  return book.seriesSequence != null ? `${book.series} #${book.seriesSequence}` : book.series;
}

function fileName(path: string): string {
  return path.slice(path.lastIndexOf('/') + 1);
}

function folderOf(path: string): string {
  const slash = path.lastIndexOf('/');
  return slash > 0 ? path.slice(0, slash) : '';
}

function fileFacts(file: ScanFile): string {
  const type = fileName(file.path).split('.').pop()?.toUpperCase();
  return [formatBytes(file.sizeBytes), type].filter(Boolean).join(' · ');
}

/** Why candidates tied: "Scores 1010 and 1010 — too close to call." */
function tieReason(candidates: { score: number }[], margin: number): string {
  const scores = candidates.map((c) => c.score);
  const listed = scores.length === 2 ? `${scores[0]} and ${scores[1]}` : scores.join(', ');
  return `Scores ${listed} — too close to call. A match needs a lead of ${margin} points.`;
}

function rowKey(row: Row, index: number): string {
  const item = row.item as { bookId?: string; uri?: string; path?: string };
  return `${row.section}:${item.bookId ?? item.uri ?? item.path ?? ''}:${index}`;
}

export default function DownloadScanScreen({ navigation }: any) {
  const styles = useStyles(createStyles);
  const { colors } = useTheme();
  const now = useNow(60_000);
  const [scan, setScan] = useState<DownloadScan | null>(null);
  const [loading, setLoading] = useState(true);
  const [scanning, setScanning] = useState(false);
  const [collapsed, setCollapsed] = useState<Set<ScanListName>>(() => new Set(['present']));
  const [selected, setSelected] = useState<Row | null>(null);
  const [copied, setCopied] = useState(false);

  const reload = useCallback(async () => {
    try {
      setScan(await loadLastScan());
    } catch (error) {
      console.error('[DownloadScan] Could not read the last scan:', error);
    } finally {
      setLoading(false);
    }
  }, []);

  // Also picks up a scan Settings or the background check ran while this was away.
  useFocusEffect(
    useCallback(() => {
      reload();
    }, [reload]),
  );

  const scanNow = async (confirmMassMissing = false) => {
    setScanning(true);
    try {
      const result = await runReconcile('manual', { confirmMassMissing });
      // Every other refusal is saved with the scan and shown in its banner.
      if (result?.aborted === 'busy') Alert.alert('Scan Not Possible', describeAbort('busy'));
    } catch (error: any) {
      console.error('[DownloadScan] Scan failed:', error);
      Alert.alert('Scan Failed', error?.message || String(error));
    } finally {
      setScanning(false);
      await reload();
    }
  };

  const confirmMarkMissing = () => {
    if (!scan) return;
    Alert.alert(
      `Mark ${scan.counts.missing} books as not downloaded?`,
      'Nothing is deleted. If the folder was moved or its storage removed, fix that first and scan again.',
      [
        { text: 'Cancel', style: 'cancel' },
        { text: 'Mark Not Downloaded', style: 'destructive', onPress: () => scanNow(true) },
      ],
    );
  };

  const toggle = (name: ScanListName) => {
    setCollapsed((current) => {
      const next = new Set(current);
      if (next.has(name)) next.delete(name);
      else next.add(name);
      return next;
    });
  };

  const sections = useMemo(() => {
    if (!scan) return [];
    return SECTIONS.filter((name) => (scan[name]?.length ?? 0) > 0).map((name) => ({
      name,
      total: scan.counts[name],
      shown: scan[name].length,
      data: collapsed.has(name) ? [] : (scan[name] as Row['item'][]).map((item) => ({ section: name, item }) as Row),
    }));
  }, [scan, collapsed]);

  /** A path as it reads in a file manager: inside the folder, prefixed with its name. */
  const fullPath = (path: string, inFolder: boolean): string =>
    inFolder && scan?.folderName ? `${scan.folderName}/${path}` : path;

  const copyPath = (path: string) => {
    try {
      copyTextToClipboard(path);
      setCopied(true);
    } catch (error: any) {
      Alert.alert('Copy Failed', error?.message || String(error));
    }
  };

  const openRow = (row: Row) => {
    setCopied(false);
    setSelected(row);
  };

  // ---- rows -----------------------------------------------------------------------

  const renderBookRow = (row: Row, book: ScanBook, path: string, note?: string) => (
    <TouchableOpacity style={styles.row} onPress={() => openRow(row)} accessibilityRole="button">
      <View style={styles.rowText}>
        <Text style={styles.rowTitle} numberOfLines={2}>{book.title}</Text>
        {book.authors.length > 0 && (
          <Text style={styles.rowCaption} numberOfLines={1}>{book.authors.join(', ')}</Text>
        )}
        {!!path && (
          <Text style={styles.rowPath} numberOfLines={1} ellipsizeMode="middle">{path}</Text>
        )}
        {!!note && <Text style={styles.rowNote} numberOfLines={2}>{note}</Text>}
      </View>
      <Ionicons name="chevron-forward" size={18} color={colors.textSecondary} />
    </TouchableOpacity>
  );

  const renderFileRow = (row: Row, file: ScanFile, note?: string) => (
    <TouchableOpacity style={styles.row} onPress={() => openRow(row)} accessibilityRole="button">
      <View style={styles.rowText}>
        <Text style={styles.rowTitle} numberOfLines={2}>{fileName(file.path)}</Text>
        <Text style={styles.rowPath} numberOfLines={1} ellipsizeMode="middle">
          {folderOf(file.path) || 'Top of the download folder'}
        </Text>
        <Text style={styles.rowCaption}>{fileFacts(file)}</Text>
        {!!note && <Text style={styles.rowNote} numberOfLines={2}>{note}</Text>}
      </View>
      <Ionicons name="chevron-forward" size={18} color={colors.textSecondary} />
    </TouchableOpacity>
  );

  const renderRow = ({ item: row }: { item: Row }) => {
    switch (row.section) {
      case 'linked':
        return renderBookRow(row, row.item, row.item.path);
      case 'missing':
        return renderBookRow(row, row.item, row.item.previousPath, 'Was here');
      case 'present':
        return renderBookRow(row, row.item, row.item.path);
      case 'unverifiable':
        return renderBookRow(row, row.item, row.item.path, UNVERIFIABLE_REASON[row.item.reason]);
      case 'duplicates':
        return renderBookRow(
          row,
          row.item,
          row.item.paths[0],
          `In ${row.item.paths.length} places${row.item.linked ? '' : ' — not linked'}`,
        );
      case 'ambiguous':
        return renderFileRow(row, row.item, `Could be: ${row.item.candidates.map((c) => c.title).join(' or ')}`);
      case 'unmatched':
        return renderFileRow(row, row.item);
    }
  };

  const renderSectionHeader = ({ section }: { section: (typeof sections)[number] }) => {
    const meta = SECTION_META[section.name];
    const isCollapsed = collapsed.has(section.name);
    return (
      <TouchableOpacity
        style={styles.sectionHeader}
        onPress={() => toggle(section.name)}
        accessibilityRole="button"
        accessibilityState={{ expanded: !isCollapsed }}
      >
        <View style={styles.sectionHeaderRow}>
          <Text style={styles.sectionTitle}>{meta.title} ({section.total})</Text>
          <Ionicons name={isCollapsed ? 'chevron-down' : 'chevron-up'} size={18} color={colors.textSecondary} />
        </View>
        {!!scan && <Text style={styles.sectionDescription}>{meta.describe(scan)}</Text>}
        {section.shown < section.total && (
          <Text style={styles.sectionDescription}>Showing the first {section.shown}.</Text>
        )}
      </TouchableOpacity>
    );
  };

  // ---- header ---------------------------------------------------------------------

  const renderAbort = (current: DownloadScan) => {
    switch (current.aborted) {
      case null:
        if (current.counts.missing === 0 || missingWereCleared(current)) return null;
        return (
          <Banner
            tone="info"
            title={`${current.counts.missing} downloaded ${current.counts.missing === 1 ? 'book was' : 'books were'} not found`}
            action={
              <Button
                title="Scan now to update them"
                variant="outlined"
                onPress={() => scanNow()}
                disabled={scanning}
              />
            }
          >
            This was an automatic check, which never marks books as not downloaded — so nothing was changed. A scan
            you start marks them as not downloaded (nothing is deleted).
          </Banner>
        );
      case 'busy':
        return null;
      case 'mass_missing':
        return (
          <Banner
            tone="warning"
            title={`${current.counts.missing} downloaded books weren't found`}
            action={
              <Button
                title="Mark them as not downloaded"
                variant="outlined"
                state="warning"
                onPress={confirmMarkMissing}
                disabled={scanning}
              />
            }
          >
            That's more than a quarter of your downloads at once, which usually means the folder was moved or
            its storage removed — so nothing was changed. If you deleted them yourself, mark them below.
          </Banner>
        );
      case 'no_directory':
        return <Banner tone="info" title="No download folder">Choose one in Settings → Storage, then scan.</Banner>;
      case 'no_permission':
        return (
          <Banner tone="error" title="No access to the download folder">
            LibriSync lost its permission for the folder. Choose it again in Settings → Storage. Nothing was changed.
          </Banner>
        );
      case 'not_accessible':
        return (
          <Banner tone="error" title="The folder couldn't be read">
            The folder is gone or part of it couldn't be read (is its storage removed?). Nothing was changed.
          </Banner>
        );
    }
  };

  const renderSummary = () => {
    if (!scan) return null;
    const { counts } = scan;
    const facts: [string, number][] = [
      ['Audio files checked', counts.filesScanned],
      ['Still in place', counts.present],
      ['Linked this scan', counts.linked],
      ['No longer found', counts.missing],
      ['Unclear matches', counts.ambiguous],
      ["Didn't match a book", counts.unmatched],
      ['Found more than once', counts.duplicates],
      ["Couldn't check", counts.unverifiable],
    ];
    const ran = formatRelative(new Date(scan.startedAt).toISOString(), now);

    return (
      <View style={styles.summary}>
        {renderAbort(scan)}
        <View style={styles.card}>
          <Text style={styles.cardTitle}>Ran {ran}</Text>
          <Text style={styles.cardLine}>
            {formatDateTime(scan.startedAt)} · took {formatDuration(scan.durationMs)}
          </Text>
          <Text style={styles.cardLine}>{MODE_LABEL[scan.mode]}</Text>
          {!!(scan.folderName || scan.folder) && (
            <Text style={styles.cardLine} numberOfLines={1} ellipsizeMode="middle">
              Folder: {scan.folderName || scan.folder}
            </Text>
          )}
          {(!scan.aborted || scan.aborted === 'mass_missing') && (
            <View style={styles.counts}>
              {facts.map(([label, value]) => (
                <View key={label} style={styles.countRow}>
                  <Text style={styles.countLabel}>{label}</Text>
                  <Text style={styles.countValue}>{value}</Text>
                </View>
              ))}
            </View>
          )}
        </View>
        {scan.errors.length > 0 && (
          <Banner
            tone="error"
            title={`${scan.errors.length} ${scan.errors.length === 1 ? 'problem' : 'problems'} during the scan`}
          >
            <Text style={styles.errorText} selectable>{scan.errors.slice(0, 5).join('\n')}</Text>
          </Banner>
        )}
      </View>
    );
  };

  // ---- detail sheet ---------------------------------------------------------------

  const fact = (label: string, value: string | null | undefined) =>
    value ? (
      <View key={label} style={styles.fact}>
        <Text style={styles.factLabel}>{label}</Text>
        <Text style={styles.factValue} selectable>{value}</Text>
      </View>
    ) : null;

  const bookFacts = (book: ScanBook) => [
    fact('Author', book.authors.join(', ')),
    fact('Series', seriesLabel(book)),
    fact('Store', storeName(book.provider)),
    fact('Book id', book.bookId),
  ];

  const fileDetails = (file: ScanFile) => [
    fact('Location', fullPath(file.path, true)),
    fact('Size', formatBytes(file.sizeBytes)),
    fact('Modified', formatDateTime(file.modified)),
    fact('Type', fileName(file.path).split('.').pop()?.toUpperCase()),
  ];

  /** The sheet's title, what to show, and which path "Copy path" copies. */
  const describeSelected = (row: Row): { title: string; subtitle?: string; body: React.ReactNode; path: string } => {
    switch (row.section) {
      case 'linked':
        return {
          title: row.item.title,
          subtitle: 'Linked this scan — marked as downloaded.',
          body: [...fileDetails(row.item), ...bookFacts(row.item)],
          path: fullPath(row.item.path, true),
        };
      case 'missing': {
        const path = fullPath(row.item.previousPath, row.item.inFolder);
        return {
          title: row.item.title,
          subtitle:
            scan && missingWereCleared(scan)
              ? 'Not found where it was saved, so marked as not downloaded. Nothing was deleted.'
              : 'Not found where it was saved. Not changed — a scan you start marks it as not downloaded.',
          body: [fact('Was saved at', path), ...bookFacts(row.item)],
          path,
        };
      }
      case 'present': {
        const path = fullPath(row.item.path, row.item.inFolder);
        return {
          title: row.item.title,
          subtitle: row.item.inFolder ? 'Still in place.' : 'Still in place, outside the download folder.',
          body: [fact('Location', path), ...bookFacts(row.item)],
          path,
        };
      }
      case 'unverifiable': {
        const path = fullPath(row.item.path, row.item.inFolder);
        return {
          title: row.item.title,
          subtitle: `${UNVERIFIABLE_REASON[row.item.reason] ?? "Couldn't be checked."} Left as it is.`,
          body: [fact('Saved at', path), ...bookFacts(row.item)],
          path,
        };
      }
      case 'duplicates':
        return {
          title: row.item.title,
          subtitle: row.item.linked
            ? 'Found in more than one place. The first is the one LibriSync uses; the others are extra copies. Nothing was changed.'
            : "Found in more than one place, so LibriSync didn't pick one. Remove the extra copies and scan again to link it.",
          body: [
            ...row.item.paths.map((path, i) =>
              fact(i === 0 && row.item.linked ? 'In use' : `Copy ${row.item.linked ? i : i + 1}`, path),
            ),
            ...bookFacts(row.item),
          ],
          path: row.item.paths[0],
        };
      case 'ambiguous':
        return {
          title: fileName(row.item.path),
          subtitle: 'Could be more than one book, so it was left alone.',
          body: [
            ...fileDetails(row.item),
            <Text key="why" style={styles.sheetSectionTitle}>Could be</Text>,
            <Text key="reason" style={styles.sheetNote}>
              {tieReason(row.item.candidates, scan?.minScoreMargin ?? 0)}
            </Text>,
            ...row.item.candidates.map((candidate) => (
              <View key={candidate.bookId} style={styles.candidate}>
                <View style={styles.candidateHeader}>
                  <Text style={styles.candidateTitle}>{candidate.title}</Text>
                  <Text style={styles.candidateScore}>{candidate.score}</Text>
                </View>
                <Text style={styles.candidateLine} selectable>
                  {[
                    candidate.authors.join(', '),
                    seriesLabel(candidate),
                    storeName(candidate.provider),
                    candidate.bookId,
                  ].filter(Boolean).join(' · ')}
                </Text>
              </View>
            )),
          ],
          path: fullPath(row.item.path, true),
        };
      case 'unmatched':
        return {
          title: fileName(row.item.path),
          subtitle: "Didn't match any book in the library, so it was left alone.",
          body: fileDetails(row.item),
          path: fullPath(row.item.path, true),
        };
    }
  };

  const sheet = selected ? describeSelected(selected) : null;

  // ---- screen ---------------------------------------------------------------------

  const header = (
    <View style={styles.header}>
      <View style={styles.headerTitleRow}>
        {navigation.canGoBack() && (
          <TouchableOpacity onPress={() => navigation.goBack()} style={styles.backButton} accessibilityLabel="Back">
            <Ionicons name="chevron-back" size={24} color={colors.textPrimary} />
          </TouchableOpacity>
        )}
        <Text style={styles.headerTitle} numberOfLines={1}>Folder Scan</Text>
      </View>
      {!!scan && (
        <TouchableOpacity
          style={styles.headerButton}
          onPress={() => scanNow()}
          disabled={scanning}
          accessibilityRole="button"
          accessibilityState={{ busy: scanning, disabled: scanning }}
        >
          {scanning ? (
            <ActivityIndicator size="small" color={colors.accent} />
          ) : (
            <Ionicons name="refresh" size={18} color={colors.accent} />
          )}
          <Text style={styles.headerButtonText}>{scanning ? 'Scanning…' : 'Scan again'}</Text>
        </TouchableOpacity>
      )}
    </View>
  );

  let content: React.ReactNode;
  if (loading) {
    content = (
      <View style={styles.empty}>
        <ActivityIndicator color={colors.accent} />
      </View>
    );
  } else if (!scan) {
    content = (
      <View style={styles.empty}>
        <Ionicons name="folder-open-outline" size={48} color={colors.textSecondary} />
        <Text style={styles.emptyTitle}>No scan yet</Text>
        <Text style={styles.emptyText}>
          A scan checks that downloaded books are still in the download folder, and finds books already
          there. Files are never changed.
        </Text>
        <Button title="Scan now" state="primary" onPress={() => scanNow()} loading={scanning} />
      </View>
    );
  } else {
    content = (
      <SectionList
        sections={sections}
        keyExtractor={rowKey}
        renderItem={renderRow}
        renderSectionHeader={renderSectionHeader}
        ListHeaderComponent={renderSummary()}
        ListEmptyComponent={
          scan.aborted ? null : <Text style={styles.allClear}>Nothing to report: every file is accounted for.</Text>
        }
        contentContainerStyle={styles.content}
        stickySectionHeadersEnabled={false}
        initialNumToRender={20}
        windowSize={11}
      />
    );
  }

  return (
    <SafeAreaView style={styles.container} edges={['top', 'left', 'right']}>
      {header}
      {content}
      {!!sheet && (
        <BottomSheet visible title={sheet.title} subtitle={sheet.subtitle} onClose={() => setSelected(null)}>
          <ScrollView contentContainerStyle={styles.sheetContent}>
            {sheet.body}
            {!!sheet.path && (
              <Button
                title={copied ? 'Copied' : 'Copy path'}
                variant="outlined"
                state="primary"
                onPress={() => copyPath(sheet.path)}
                style={styles.copyButton}
              />
            )}
          </ScrollView>
        </BottomSheet>
      )}
    </SafeAreaView>
  );
}

const createStyles = (theme: Theme) => ({
  container: {
    flex: 1,
    backgroundColor: theme.colors.background,
  },
  header: {
    flexDirection: 'row' as const,
    justifyContent: 'space-between' as const,
    alignItems: 'center' as const,
    padding: theme.spacing.lg,
    borderBottomWidth: 1,
    borderBottomColor: theme.colors.border,
  },
  headerTitleRow: {
    flexDirection: 'row' as const,
    alignItems: 'center' as const,
    flexShrink: 1,
  },
  backButton: {
    marginRight: theme.spacing.sm,
    marginLeft: -theme.spacing.sm,
    padding: theme.spacing.xs,
  },
  headerTitle: {
    ...theme.typography.title,
    flexShrink: 1,
  },
  headerButton: {
    flexDirection: 'row' as const,
    alignItems: 'center' as const,
    gap: theme.spacing.xs,
    paddingVertical: theme.spacing.xs,
    paddingHorizontal: theme.spacing.sm,
    borderRadius: 8,
    borderWidth: 1,
    borderColor: theme.colors.border,
    marginLeft: theme.spacing.sm,
  },
  headerButtonText: {
    ...theme.typography.caption,
    color: theme.colors.accent,
  },
  content: {
    padding: theme.spacing.lg,
  },
  summary: {
    marginBottom: theme.spacing.sm,
  },
  card: {
    backgroundColor: theme.colors.backgroundSecondary,
    padding: theme.spacing.md,
    borderRadius: 8,
    marginBottom: theme.spacing.sm,
    borderWidth: 1,
    borderColor: theme.colors.border,
  },
  cardTitle: {
    ...theme.typography.body,
    fontWeight: '600' as const,
  },
  cardLine: {
    ...theme.typography.caption,
    marginTop: theme.spacing.xs,
  },
  counts: {
    marginTop: theme.spacing.md,
    borderTopWidth: 1,
    borderTopColor: theme.colors.border,
    paddingTop: theme.spacing.sm,
  },
  countRow: {
    flexDirection: 'row' as const,
    justifyContent: 'space-between' as const,
    paddingVertical: theme.spacing.xs,
  },
  countLabel: {
    ...theme.typography.caption,
  },
  countValue: {
    ...theme.typography.caption,
    color: theme.colors.textPrimary,
    fontWeight: '600' as const,
  },
  errorText: {
    ...theme.typography.caption,
    color: theme.colors.textPrimary,
  },
  sectionHeader: {
    marginTop: theme.spacing.md,
    marginBottom: theme.spacing.sm,
  },
  sectionHeaderRow: {
    flexDirection: 'row' as const,
    justifyContent: 'space-between' as const,
    alignItems: 'center' as const,
  },
  sectionTitle: {
    ...theme.typography.caption,
    color: theme.colors.textPrimary,
    fontWeight: '600' as const,
    textTransform: 'uppercase' as const,
  },
  sectionDescription: {
    ...theme.typography.caption,
    marginTop: theme.spacing.xs,
  },
  row: {
    flexDirection: 'row' as const,
    alignItems: 'center' as const,
    backgroundColor: theme.colors.backgroundSecondary,
    padding: theme.spacing.md,
    borderRadius: 8,
    marginBottom: theme.spacing.sm,
    borderWidth: 1,
    borderColor: theme.colors.border,
  },
  rowText: {
    flex: 1,
    paddingRight: theme.spacing.sm,
  },
  rowTitle: {
    ...theme.typography.body,
    fontWeight: '600' as const,
  },
  rowCaption: {
    ...theme.typography.caption,
    marginTop: theme.spacing.xs,
  },
  rowPath: {
    ...theme.typography.caption,
    color: theme.colors.textTertiary,
    marginTop: theme.spacing.xs,
  },
  rowNote: {
    ...theme.typography.caption,
    color: theme.colors.accent,
    marginTop: theme.spacing.xs,
  },
  allClear: {
    ...theme.typography.caption,
    textAlign: 'center' as const,
    marginTop: theme.spacing.lg,
  },
  empty: {
    flex: 1,
    justifyContent: 'center' as const,
    alignItems: 'center' as const,
    paddingHorizontal: theme.spacing.lg,
    gap: theme.spacing.sm,
  },
  emptyTitle: {
    ...theme.typography.subtitle,
  },
  emptyText: {
    ...theme.typography.caption,
    textAlign: 'center' as const,
    marginBottom: theme.spacing.md,
  },
  sheetContent: {
    paddingBottom: theme.spacing.md,
  },
  fact: {
    marginBottom: theme.spacing.sm,
  },
  factLabel: {
    ...theme.typography.caption,
  },
  factValue: {
    ...theme.typography.body,
  },
  sheetSectionTitle: {
    ...theme.typography.caption,
    color: theme.colors.textPrimary,
    fontWeight: '600' as const,
    textTransform: 'uppercase' as const,
    marginTop: theme.spacing.md,
  },
  sheetNote: {
    ...theme.typography.caption,
    marginTop: theme.spacing.xs,
    marginBottom: theme.spacing.sm,
  },
  candidate: {
    backgroundColor: theme.colors.backgroundSecondary,
    borderRadius: 8,
    padding: theme.spacing.sm,
    marginBottom: theme.spacing.sm,
    borderWidth: 1,
    borderColor: theme.colors.border,
  },
  candidateHeader: {
    flexDirection: 'row' as const,
    justifyContent: 'space-between' as const,
    alignItems: 'flex-start' as const,
  },
  candidateTitle: {
    ...theme.typography.body,
    fontWeight: '600' as const,
    flex: 1,
    paddingRight: theme.spacing.sm,
  },
  candidateScore: {
    ...theme.typography.mono,
  },
  candidateLine: {
    ...theme.typography.caption,
    marginTop: theme.spacing.xs,
  },
  copyButton: {
    marginTop: theme.spacing.md,
  },
});
