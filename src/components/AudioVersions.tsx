import React, { useEffect, useState } from 'react';
import { Text, TouchableOpacity, View } from 'react-native';
import { getBookAudioVersions, type Book, type BookAudioVersions } from '../../modules/expo-rust-bridge';
import { useStyles, type Theme } from '../hooks/useStyles';
import { audioVersions } from '../services/bookAudioVersions';
import { getDatabasePath } from '../utils/appPaths';

interface AudioVersionsProps {
  book: Book;
  onSpatialChange: (asin: string, spatial: boolean) => void;
}

/** Catalogue information only. These rows do not select a download or playback format. */
export default function AudioVersions({ book, onSpatialChange }: AudioVersionsProps) {
  const styles = useStyles(createStyles);
  const asin = book.audible_product_id;
  const [versions, setVersions] = useState<BookAudioVersions | null>(null);
  const [status, setStatus] = useState<'loading' | 'ready' | 'checking' | 'checked' | 'error'>('loading');

  useEffect(() => {
    let active = true;
    getBookAudioVersions(getDatabasePath(), asin).then(saved => {
      if (!active) return;
      setVersions(saved);
      setStatus('ready');
    }).catch(() => {
      if (active) setStatus('error');
    });
    return () => { active = false; };
  }, [asin]);

  const checkAudible = async () => {
    setStatus('checking');
    try {
      const updated = await getBookAudioVersions(getDatabasePath(), asin, true);
      setVersions(updated);
      setStatus('checked');
      if (updated.is_spatial !== (versions?.is_spatial ?? !!book.is_spatial)) {
        onSpatialChange(asin, updated.is_spatial);
      }
    } catch {
      // Keep the last successful sync visible when the catalogue is unreachable.
      setStatus('error');
    }
  };

  const rows = audioVersions(versions ?? {
    available_codecs: null,
    audio_assets: null,
    is_spatial: !!book.is_spatial,
  });
  const busy = status === 'loading' || status === 'checking';
  const checked = status === 'checked';
  return (
    <View style={styles.section}>
      <View style={styles.heading}>
        <Text style={styles.title} accessibilityRole="header">Available versions</Text>
        <TouchableOpacity
          accessibilityRole="button"
          accessibilityHint="Checks this title in the Audible catalog."
          disabled={busy || checked}
          onPress={checkAudible}
          style={styles.checkButton}
        >
          <Text style={styles.action} accessibilityLiveRegion="polite">
            {checked ? '✓ Checked' : status === 'checking' ? 'Checking…' : 'Check Audible'}
          </Text>
        </TouchableOpacity>
      </View>
      {rows.map(row => (
        <View key={`${row.label}|${row.codes}`} style={styles.version}>
          <Text style={styles.label}>{row.label}</Text>
          {!!row.codes && <Text selectable style={styles.codes}>{row.codes}</Text>}
        </View>
      ))}
      {rows.some(row => row.spatial) && (
        <Text style={styles.note}>LibriSync plays this title in stereo.</Text>
      )}
      {status === 'error' ? (
        <Text style={styles.error} accessibilityLiveRegion="polite">
          {rows.length > 0
            ? 'Couldn’t check Audible. Showing saved versions.'
            : 'Couldn’t load audio versions. Try again or sync your library.'}
        </Text>
      ) : rows.length === 0 && !busy && (
        <Text style={styles.note}>
          {checked ? 'Audible listed no audio versions.' : 'Check Audible or sync your library to see audio versions.'}
        </Text>
      )}
    </View>
  );
}

const createStyles = (theme: Theme) => ({
  section: {
    marginVertical: theme.spacing.sm,
    paddingBottom: theme.spacing.sm,
    borderTopWidth: 1,
    borderBottomWidth: 1,
    borderColor: theme.colors.border,
  },
  heading: {
    flexDirection: 'row' as const,
    alignItems: 'center' as const,
    flexWrap: 'wrap' as const,
    justifyContent: 'space-between' as const,
    columnGap: theme.spacing.sm,
  },
  title: {
    ...theme.typography.body,
    fontWeight: '600' as const,
  },
  checkButton: {
    minHeight: 44,
    justifyContent: 'center' as const,
  },
  action: {
    ...theme.typography.caption,
    fontWeight: '600' as const,
    color: theme.colors.accent,
  },
  version: {
    marginBottom: theme.spacing.sm,
  },
  label: {
    ...theme.typography.caption,
    color: theme.colors.textPrimary,
  },
  codes: {
    ...theme.typography.mono,
    color: theme.colors.textSecondary,
    fontSize: 12,
  },
  note: {
    ...theme.typography.caption,
    color: theme.colors.textSecondary,
  },
  error: {
    ...theme.typography.caption,
    color: theme.colors.warning,
  },
});
