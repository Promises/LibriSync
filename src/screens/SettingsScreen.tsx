import React, { useState, useEffect, useRef, useCallback } from 'react';
import { View, Text, TouchableOpacity, ScrollView, Switch, Alert, Platform, Linking, ActivityIndicator } from 'react-native';
import { SafeAreaView } from 'react-native-safe-area-context';
import { Ionicons } from '@expo/vector-icons';
import { useFocusEffect } from '@react-navigation/native';
import * as Updates from 'expo-updates';
import Constants from 'expo-constants';
import { useStyles } from '../hooks/useStyles';
import { useTheme } from '../styles/theme';
import type { Theme } from '../hooks/useStyles';
import { File, Paths } from 'expo-file-system';
import * as DocumentPicker from 'expo-document-picker';
import * as SecureStore from 'expo-secure-store';
import {
  scheduleTokenRefresh,
  scheduleLibrarySync,
  cancelTokenRefresh,
  cancelLibrarySync,
  exportDatabase,
  getAllAccounts,
  enableAutoDownload,
  disableAutoDownload,
  isAutoDownloadEnabled,
  cancelAllDownloads,
  cancelAllProcesses,
  copyTextToClipboard,
  getDownloadReconcileLastRun,
  getImportPlusTitles,
  setImportPlusTitles,
  getDailyDownloadLimit,
  setDailyDownloadLimit,
  ExpoRustBridge,
} from '../../modules/expo-rust-bridge';
import type { DownloadScanSummary, TagUpdateSummary } from '../../modules/expo-rust-bridge';
import { getDatabaseFiles, getDatabasePath } from '../utils/appPaths';
import { useProviders } from '../contexts/ProvidersContext';
import { BOOK_SOURCES } from '../services/providers/registry';
import { formatAudibleAccountName, needsAndroidRegistration } from '../services/providers/audible';
import { useActiveDownloadCount } from '../hooks/useActiveDownloadCount';
import { getLastSyncReport } from '../services/diagnostics';
import { checkForUpdate, isGithubReleaseBuild, type UpdateInfo } from '../utils/versionCheck';
import { isServerModeEnabled } from '../config/serverMode';
import ServerSettingsSection from '../components/server/ServerSettingsSection';
import {
  describeAbort,
  describeReconcile,
  loadLastScanSummary,
  runReconcile,
  summarizeScan,
  type ReconcileTrigger,
} from '../services/reconcile';
import { describeTagUpdate, loadLastTagUpdate, runTagUpdate, summarizeTagUpdate } from '../services/tagUpdate';
import { formatRelative } from '../components/server/serverUi';
import { pickDirectory, pickDirectoryUri } from '../utils/pickDirectory';
import OptionStepper from '../components/OptionStepper';

const DOWNLOAD_PATH_KEY = 'download_path';
const NAMING_PATTERN_KEY = 'naming_pattern';
const PODCAST_NAMING_PATTERN_KEY = 'podcast_naming_pattern';
const SMART_PLAYER_COVER_KEY = 'smart_player_cover_enabled';
const SYNC_FREQUENCY_KEY = 'sync_frequency';
const SYNC_WIFI_ONLY_KEY = 'sync_wifi_only';
const AUTO_TOKEN_REFRESH_KEY = 'auto_token_refresh';
const DEBUG_MODE_KEY = 'debug_mode_enabled';
const INCLUDE_PODCASTS_KEY = 'include_podcasts';

type SyncFrequency = 'manual' | '1h' | '6h' | '12h' | '24h';
type NamingPattern = 'flat_file' | 'author_book_folder' | 'author_series_book';
type PodcastNamingPattern = 'podcast_episode_folder' | 'podcast_flat_file';
type DownloadMode = 'parallel' | 'sequential';
type DownloadFormat = 'm4b' | 'mp3';
type AudibleQuality = 'standard' | 'xhe' | 'spatial';

/** Choices for the daily auto-download limit; 0 is "no limit". */
const DAILY_DOWNLOAD_LIMIT_OPTIONS = [0, 1, 2, 3, 5, 10, 20, 50] as const;

const formatDailyDownloadLimit = (limit: number): string => (limit === 0 ? 'Off' : String(limit));

export default function SettingsScreen({ navigation }: any) {
  const styles = useStyles(createStyles);
  const { colors } = useTheme();
  const { providers, setProvider } = useProviders();
  const activeDownloads = useActiveDownloadCount();
  const [downloadPath, setDownloadPath] = useState<string | null>(null);
  const [namingPattern, setNamingPattern] = useState<NamingPattern>('author_series_book');
  const [podcastNamingPattern, setPodcastNamingPattern] = useState<PodcastNamingPattern>('podcast_episode_folder');
  const [smartPlayerCover, setSmartPlayerCover] = useState(false);
  const [validateDownloads, setValidateDownloads] = useState(true);
  const [downloadMode, setDownloadMode] = useState<DownloadMode>('parallel');
  const [downloadFormat, setDownloadFormat] = useState<DownloadFormat>('m4b');
  const [audibleQuality, setAudibleQuality] = useState<AudibleQuality>('standard');
  // Whether this device can decrypt Audible's Widevine renditions; null until known.
  const [widevineCapable, setWidevineCapable] = useState<boolean | null>(null);
  const [widevineReason, setWidevineReason] = useState<string | null>(null);
  const [isLoading, setIsLoading] = useState(true);
  const [scanning, setScanning] = useState(false);
  const [lastScanAt, setLastScanAt] = useState(0);
  const [lastScan, setLastScan] = useState<DownloadScanSummary | null>(null);
  const [updatingTags, setUpdatingTags] = useState(false);
  const [lastTagUpdate, setLastTagUpdate] = useState<TagUpdateSummary | null>(null);

  // Sync settings
  const [syncFrequency, setSyncFrequency] = useState<SyncFrequency>('manual');
  const [syncWifiOnly, setSyncWifiOnly] = useState(true);
  const [autoTokenRefresh, setAutoTokenRefresh] = useState(true);
  const [includePodcasts, setIncludePodcasts] = useState(true);
  const [autoDownload, setAutoDownload] = useState(false); // default off — opt-in feature
  const [dailyDownloadLimit, setDailyDownloadLimitState] = useState(0); // 0 = no limit
  const [importPlusTitles, setImportPlusTitlesState] = useState(true);

  // Secret debug mode activation
  const tapTimestamps = useRef<number[]>([]);
  const [tapCount, setTapCount] = useState(0);

  // Update check
  const [updateInfo, setUpdateInfo] = useState<UpdateInfo | null>(null);

  // The last folder scan can change while away: the details screen, or the daily check.
  useFocusEffect(
    useCallback(() => {
      refreshLastScan();
    }, []),
  );

  // Load saved settings on mount
  useEffect(() => {
    loadSettings();
  }, []);

  // Check for updates on GitHub release builds
  useEffect(() => {
    if (!isGithubReleaseBuild()) return;
    checkForUpdate().then(info => {
      if (info?.isUpdateAvailable) setUpdateInfo(info);
    });
  }, []);

  const loadSettings = async () => {
    try {
      const [savedPath, savedSyncFreq, savedSyncWifi, savedAutoRefresh, savedIncludePodcasts] = await Promise.all([
        SecureStore.getItemAsync(DOWNLOAD_PATH_KEY),
        SecureStore.getItemAsync(SYNC_FREQUENCY_KEY),
        SecureStore.getItemAsync(SYNC_WIFI_ONLY_KEY),
        SecureStore.getItemAsync(AUTO_TOKEN_REFRESH_KEY),
        SecureStore.getItemAsync(INCLUDE_PODCASTS_KEY),
      ]);

      if (savedPath) {
        setDownloadPath(savedPath);
        if (Platform.OS === 'android') {
          ExpoRustBridge.setDownloadDirectory(savedPath);
        }
      }
      if (savedSyncFreq) setSyncFrequency(savedSyncFreq as SyncFrequency);
      if (savedSyncWifi !== null) setSyncWifiOnly(savedSyncWifi === 'true');
      if (savedAutoRefresh !== null) setAutoTokenRefresh(savedAutoRefresh === 'true');
      if (savedIncludePodcasts !== null) setIncludePodcasts(savedIncludePodcasts !== 'false');

      // Load naming pattern and Smart Player cover from native SharedPreferences
      if (Platform.OS === 'android') {
        try {
          const [namingResult, podcastNamingResult, coverResult, validationResult, downloadModeResult, downloadFormatResult, qualityResult, widevineResult] = await Promise.all([
            ExpoRustBridge.getNamingPattern(),
            ExpoRustBridge.getPodcastNamingPattern(),
            ExpoRustBridge.getSmartPlayerCover(),
            ExpoRustBridge.getValidationLevel(),
            ExpoRustBridge.getDownloadMode(),
            ExpoRustBridge.getDownloadFormat(),
            // Optional on native builds that predate the Audible quality setting.
            ExpoRustBridge.getAudibleQuality?.() ?? Promise.resolve(null),
            ExpoRustBridge.getWidevineCapabilities?.() ?? Promise.resolve(null),
          ]);

          if (namingResult.success && namingResult.data) {
            setNamingPattern((namingResult.data as any).pattern as NamingPattern);
          }

          if (podcastNamingResult.success && podcastNamingResult.data) {
            setPodcastNamingPattern((podcastNamingResult.data as any).pattern as PodcastNamingPattern);
          }

          if (coverResult.success && coverResult.data) {
            setSmartPlayerCover((coverResult.data as any).enabled);
          }

          if (validationResult.success && validationResult.data) {
            // Only "off" skips; legacy "full" / "quick" values both mean validate.
            setValidateDownloads((validationResult.data as any).level !== 'off');
          }

          if (downloadModeResult.success && downloadModeResult.data) {
            setDownloadMode((downloadModeResult.data as any).mode as DownloadMode);
          }

          if (downloadFormatResult.success && downloadFormatResult.data) {
            setDownloadFormat((downloadFormatResult.data as any).format as DownloadFormat);
          }

          if (qualityResult?.success && qualityResult.data) {
            setAudibleQuality((qualityResult.data as any).quality as AudibleQuality);
          }

          if (widevineResult?.success && widevineResult.data) {
            const caps = widevineResult.data as any;
            setWidevineCapable(!!caps.usable);
            setWidevineReason(caps.unavailable_reason ?? null);
          }

          // Reflect the native auto-download pref (default off).
          setAutoDownload(isAutoDownloadEnabled());
          setDailyDownloadLimitState(getDailyDownloadLimit());
          setImportPlusTitlesState(getImportPlusTitles());
        } catch (error) {
          console.error('[Settings] Failed to load native preferences:', error);
        }
      }
    } catch (error) {
      console.error('[Settings] Failed to load settings:', error);
    } finally {
      setIsLoading(false);
    }
  };

  const saveSettings = async (key: string, value: string) => {
    try {
      await SecureStore.setItemAsync(key, value);
    } catch (error) {
      console.error('[Settings] Failed to save setting:', key, error);
    }
  };

  const refreshLastScan = () => {
    if (Platform.OS !== 'android') return;
    try {
      setLastScanAt(getDownloadReconcileLastRun());
    } catch (error) {
      console.warn('[Settings] Could not read the last folder scan time:', error);
    }
    loadLastScanSummary()
      .then(setLastScan)
      .catch((error) => console.warn('[Settings] Could not read the last folder scan:', error));
    setLastTagUpdate(loadLastTagUpdate());
  };

  const updateTags = async () => {
    setUpdatingTags(true);
    try {
      const summary = await runTagUpdate();
      setLastTagUpdate(summary);
      Alert.alert('Tags Updated', describeTagUpdate(summary));
    } catch (error: any) {
      console.error('[Settings] Tag update failed:', error);
      Alert.alert('Tags Not Updated', error?.message || String(error));
    } finally {
      setUpdatingTags(false);
    }
  };

  const confirmUpdateTags = () => {
    Alert.alert(
      'Update Tags in Downloads',
      "Adds each book's store and ID to its downloaded M4B file, so a scan can recognise it even " +
        "if the file is renamed or moved.\n\nOnly the file's tags change; the audio isn't rewritten. " +
        'Backup or sync apps may upload the changed files again.',
      [
        { text: 'Cancel', style: 'cancel' },
        { text: 'Update', onPress: updateTags },
      ],
    );
  };

  /** "Last run: 2 min ago · 3 updated · 55 already current". */
  const formatLastTagUpdate = (): string => {
    if (!lastTagUpdate) return 'Not run yet';
    const when = formatRelative(new Date(lastTagUpdate.ranAt).toISOString(), Date.now());
    return `Last run: ${when} · ${summarizeTagUpdate(lastTagUpdate)}`;
  };

  const openScanDetails = () => navigation.navigate('DownloadScan');

  /**
   * Reconcile the download folder and report the outcome in one alert (prefixed by
   * `intro` when the scan follows choosing a folder). A run that would mark many books
   * not downloaded asks first and reruns confirmed.
   */
  const scanDownloadFolder = async (
    trigger: ReconcileTrigger,
    intro?: string,
    confirmMassMissing = false,
  ) => {
    setScanning(true);
    try {
      const result = await runReconcile(trigger, { confirmMassMissing });
      const prefix = intro ? `${intro}\n\n` : '';
      if (!result) {
        if (intro) Alert.alert('Download Folder Set', intro);
      } else if (result.aborted === 'mass_missing') {
        const shown = result.missingTitles.slice(0, 5).map((title) => `• ${title}`).join('\n');
        const more = result.missing > 5 ? `\n…and ${result.missing - 5} more` : '';
        Alert.alert(
          `${result.missing} books no longer found`,
          `${prefix}Mark them as not downloaded?\n\n${shown}${more}\n\n` +
            'Nothing is deleted. If the folder was moved or its storage removed, cancel and fix that first.',
          [
            { text: 'Cancel', style: 'cancel' },
            { text: 'Details', onPress: openScanDetails },
            {
              text: 'Mark Not Downloaded',
              style: 'destructive',
              onPress: () => scanDownloadFolder('manual', undefined, true),
            },
          ],
        );
      } else if (result.aborted) {
        Alert.alert(intro ? 'Download Folder Set' : 'Scan Not Possible', prefix + describeAbort(result.aborted));
      } else {
        Alert.alert(
          intro ? 'Download Folder Set' : 'Download Folder Scanned',
          prefix + describeReconcile(result),
          [
            { text: 'Details', onPress: openScanDetails },
            { text: 'OK', style: 'cancel' },
          ],
        );
      }
    } catch (error: any) {
      console.error('[Settings] Download folder scan failed:', error);
      Alert.alert('Scan Failed', error?.message || String(error));
    } finally {
      setScanning(false);
      refreshLastScan();
    }
  };

  const handleChooseDirectory = async () => {
    try {
      const selectedUri = await pickDirectoryUri();
      if (!selectedUri) return;

      setDownloadPath(selectedUri);
      await saveSettings(DOWNLOAD_PATH_KEY, selectedUri);
      if (Platform.OS === 'android') {
        ExpoRustBridge.setDownloadDirectory(selectedUri);
      }
      // Books already in the chosen folder are linked; the scan reports what it found.
      await scanDownloadFolder('folder_chosen', `Downloads now go to ${getDisplayPath(selectedUri)}.`);
    } catch (error: any) {
      console.error('[Settings] Directory picker error:', error);
      Alert.alert('Error', error.message || 'Failed to select directory');
    }
  };

  /** "Last scan: 3 h ago · 2 found · 1 unclear"; scans before details were saved show only when. */
  const formatLastScan = (): string => {
    const at = lastScan?.startedAt ?? lastScanAt;
    if (at <= 0) return 'Not scanned yet';
    const when = formatRelative(new Date(at).toISOString(), Date.now());
    return lastScan ? `Last scan: ${when} · ${summarizeScan(lastScan)}` : `Last scan: ${when}`;
  };

  const handleVersionTap = async () => {
    const now = Date.now();
    const thirtySecondsAgo = now - 30000;

    // Remove taps older than 30 seconds
    const recentTaps = tapTimestamps.current.filter(timestamp => timestamp > thirtySecondsAgo);
    recentTaps.push(now);
    tapTimestamps.current = recentTaps;

    setTapCount(recentTaps.length);

    if (recentTaps.length >= 10) {
      // Toggle debug mode
      try {
        const currentDebugMode = await SecureStore.getItemAsync(DEBUG_MODE_KEY);
        const isCurrentlyEnabled = currentDebugMode === 'true';
        const newValue = isCurrentlyEnabled ? 'false' : 'true';

        await SecureStore.setItemAsync(DEBUG_MODE_KEY, newValue);
        tapTimestamps.current = [];
        setTapCount(0);

        const title = isCurrentlyEnabled ? 'Debug Mode Disabled' : 'Debug Mode Enabled';
        const message = isCurrentlyEnabled
          ? 'The app will reload to hide the Debug tab.'
          : 'The app will reload to show the Debug tab.';

        Alert.alert(
          title,
          message,
          [
            {
              text: 'OK',
              onPress: async () => {
                try {
                  await Updates.reloadAsync();
                } catch (error) {
                  console.error('[Settings] Failed to reload app:', error);
                  Alert.alert('Please restart the app manually.');
                }
              }
            }
          ]
        );
      } catch (error) {
        console.error('[Settings] Failed to toggle debug mode:', error);
      }
    }
  };

  const getSyncFrequencyLabel = (freq: SyncFrequency): string => {
    switch (freq) {
      case 'manual': return 'Manual only';
      case '1h': return 'Every hour';
      case '6h': return 'Every 6 hours';
      case '12h': return 'Every 12 hours';
      case '24h': return 'Every 24 hours';
    }
  };

  const handleSyncFrequencyPress = () => {
    const options = [
      { label: 'Manual only', value: 'manual' as SyncFrequency },
      { label: 'Every hour', value: '1h' as SyncFrequency },
      { label: 'Every 6 hours', value: '6h' as SyncFrequency },
      { label: 'Every 12 hours', value: '12h' as SyncFrequency },
      { label: 'Every 24 hours', value: '24h' as SyncFrequency },
    ];

    Alert.alert(
      'Library Sync Frequency',
      'How often should the app sync your library automatically?',
      [
        ...options.map(opt => ({
          text: opt.label,
          onPress: () => handleSyncFrequencyChange(opt.value),
        })),
        { text: 'Cancel', style: 'cancel' },
      ]
    );
  };

  const handleSyncFrequencyChange = async (value: SyncFrequency) => {
    setSyncFrequency(value);
    await saveSettings(SYNC_FREQUENCY_KEY, value);

    try {
      if (value === 'manual') {
        // Cancel library sync worker
        cancelLibrarySync();
        console.log('[Settings] Library sync worker cancelled');
      } else {
        // Schedule library sync worker with the selected interval
        const hours = parseInt(value.replace('h', ''));
        scheduleLibrarySync(hours, syncWifiOnly);
        console.log(`[Settings] Library sync scheduled: every ${hours} hours, WiFi only: ${syncWifiOnly}`);
      }
    } catch (error: any) {
      console.error('[Settings] Failed to schedule/cancel library sync:', error);
      Alert.alert('Error', error.message || 'Failed to update sync schedule');
    }
  };

  const handleSyncWifiOnlyChange = async (value: boolean) => {
    setSyncWifiOnly(value);
    await saveSettings(SYNC_WIFI_ONLY_KEY, value.toString());

    // If sync is enabled, reschedule with new WiFi setting
    if (syncFrequency !== 'manual') {
      try {
        const hours = parseInt(syncFrequency.replace('h', ''));
        scheduleLibrarySync(hours, value);
        console.log(`[Settings] Library sync rescheduled: WiFi only: ${value}`);
      } catch (error: any) {
        console.error('[Settings] Failed to reschedule library sync:', error);
        Alert.alert('Error', error.message || 'Failed to update sync WiFi setting');
      }
    }
  };

  const handleAutoTokenRefreshChange = async (value: boolean) => {
    setAutoTokenRefresh(value);
    await saveSettings(AUTO_TOKEN_REFRESH_KEY, value.toString());

    try {
      if (value) {
        // Schedule token refresh as backup (24 hours)
        // Just-in-time refresh happens before each API call, this is a safety net
        scheduleTokenRefresh(24);
        console.log('[Settings] Token refresh scheduled: every 24 hours (backup mode)');
      } else {
        // Cancel token refresh worker
        cancelTokenRefresh();
        console.log('[Settings] Token refresh worker cancelled');
      }
    } catch (error: any) {
      console.error('[Settings] Failed to schedule/cancel token refresh:', error);
      Alert.alert('Error', error.message || 'Failed to update token refresh setting');
    }
  };

  const handleIncludePodcastsChange = async (value: boolean) => {
    setIncludePodcasts(value);
    await saveSettings(INCLUDE_PODCASTS_KEY, value.toString());
  };

  const handleAutoDownloadChange = (value: boolean) => {
    setAutoDownload(value);
    try {
      if (value) {
        enableAutoDownload();
        console.log('[Settings] Auto-download enabled');
      } else {
        disableAutoDownload();
        console.log('[Settings] Auto-download disabled');
      }
    } catch (error: any) {
      console.error('[Settings] Failed to toggle auto-download:', error);
      setAutoDownload(!value); // revert the switch on failure
      Alert.alert('Error', error.message || 'Failed to update auto-download');
    }
  };

  const handleDailyDownloadLimitChange = (limit: number) => {
    const previous = dailyDownloadLimit;
    setDailyDownloadLimitState(limit);
    try {
      setDailyDownloadLimit(limit);
    } catch (error: any) {
      console.error('[Settings] Failed to save the daily download limit:', error);
      setDailyDownloadLimitState(previous);
      Alert.alert('Error', error.message || 'Failed to update the daily download limit');
    }
  };

  const handleImportPlusTitlesChange = (value: boolean) => {
    setImportPlusTitlesState(value);
    try {
      setImportPlusTitles(value);
    } catch (error: any) {
      console.error('[Settings] Failed to save the Audible Plus import setting:', error);
      setImportPlusTitlesState(!value);
      Alert.alert('Error', error.message || 'Failed to update the Audible Plus setting');
    }
  };

  const handleStopAll = () => {
    Alert.alert(
      'Stop All',
      'Choose what to stop. Partial files and task state are cleaned up either way.',
      [
        { text: 'Cancel all downloads', onPress: () => runStopAll('downloads') },
        { text: 'Cancel all running processes', style: 'destructive', onPress: () => runStopAll('processes') },
        { text: 'Back', style: 'cancel' },
      ]
    );
  };

  const runStopAll = (mode: 'downloads' | 'processes') => {
    try {
      const n = mode === 'downloads' ? cancelAllDownloads() : cancelAllProcesses();
      const tasks = `${n} download task${n === 1 ? '' : 's'}`;
      Alert.alert(
        'Stopped',
        mode === 'downloads'
          ? `Cancelled all downloads (${tasks}).`
          : `Cancelled all downloads and background processes (${tasks}).`
      );
    } catch (error: any) {
      console.error('[Settings] Stop all failed:', error);
      Alert.alert('Error', error.message || 'Failed to stop');
    }
  };

  const handleSmartPlayerCoverChange = async (value: boolean) => {
    setSmartPlayerCover(value);

    try {
      await ExpoRustBridge.setSmartPlayerCover(value);
      console.log(`[Settings] Smart Audiobook Player cover: ${value}`);
    } catch (error) {
      console.error('[Settings] Failed to save Smart Player cover setting:', error);
      Alert.alert('Error', 'Failed to update Smart Player cover setting');
    }
  };

  const getNamingPatternLabel = (pattern: NamingPattern): string => {
    switch (pattern) {
      case 'flat_file': return 'Flat File';
      case 'author_book_folder': return 'Author/Book Folder';
      case 'author_series_book': return 'Author/Series+Book';
    }
  };

  const getNamingPatternExample = (pattern: NamingPattern): string => {
    switch (pattern) {
      case 'flat_file': return 'All These Worlds.m4b';
      case 'author_book_folder': return 'Dennis E. Taylor/All These Worlds/All These Worlds.m4b';
      case 'author_series_book': return 'Dennis E. Taylor/Bobiverse 3 - All These Worlds/Bobiverse 3 - All These Worlds.m4b';
    }
  };

  const handleNamingPatternPress = () => {
    const options = [
      { label: 'Flat File', value: 'flat_file' as NamingPattern, example: 'All These Worlds.m4b' },
      { label: 'Author/Book Folder', value: 'author_book_folder' as NamingPattern, example: 'Author/Title/Title.m4b' },
      { label: 'Author/Series+Book', value: 'author_series_book' as NamingPattern, example: 'Author/Series X - Title/Series X - Title.m4b' },
    ];

    Alert.alert(
      'File Naming Pattern',
      'Choose how downloaded audiobooks should be organized:',
      [
        ...options.map(opt => ({
          text: `${opt.label}\n${opt.example}`,
          onPress: () => handleNamingPatternChange(opt.value),
        })),
        { text: 'Cancel', style: 'cancel' },
      ]
    );
  };

  const handleNamingPatternChange = async (value: NamingPattern) => {
    setNamingPattern(value);

    // Save to native SharedPreferences for Kotlin download code to access
    try {
      await ExpoRustBridge.setNamingPattern(value);
      console.log(`[Settings] Naming pattern changed to: ${value}`);
      Alert.alert('Success', `File naming pattern updated to: ${getNamingPatternLabel(value)}\n\n${getNamingPatternExample(value)}`);
    } catch (error: any) {
      console.error('[Settings] Failed to save naming pattern:', error);
      Alert.alert('Error', error.message || 'Failed to update naming pattern');
    }
  };

  const handleValidateDownloadsChange = async (enabled: boolean) => {
    setValidateDownloads(enabled);
    try {
      await ExpoRustBridge.setValidationLevel(enabled ? 'full' : 'off');
      console.log(`[Settings] Download validation ${enabled ? 'enabled' : 'disabled'}`);
    } catch (error: any) {
      console.error('[Settings] Failed to save validation level:', error);
      Alert.alert('Error', error.message || 'Failed to update validation level');
    }
  };

  const getDownloadModeLabel = (mode: DownloadMode): string => {
    switch (mode) {
      case 'parallel': return 'Parallel';
      case 'sequential': return 'One at a time';
    }
  };

  const handleDownloadModePress = () => {
    Alert.alert(
      'Download Mode',
      'How simultaneous downloads run.',
      [
        { text: 'Parallel', onPress: () => handleDownloadModeChange('parallel') },
        { text: 'One at a time', onPress: () => handleDownloadModeChange('sequential') },
        { text: 'Cancel', style: 'cancel' },
      ]
    );
  };

  const handleDownloadModeChange = async (value: DownloadMode) => {
    setDownloadMode(value);
    try {
      await ExpoRustBridge.setDownloadMode(value);
      console.log(`[Settings] Download mode changed to: ${value}`);
    } catch (error: any) {
      console.error('[Settings] Failed to save download mode:', error);
      Alert.alert('Error', error.message || 'Failed to update download mode');
    }
  };

  const handleCopySyncReport = () => {
    const report = getLastSyncReport();
    if (!report) {
      Alert.alert('No Sync Report', 'Sync your library once and the report will appear here.');
      return;
    }
    try {
      copyTextToClipboard(report);
      Alert.alert('Copied', 'Sync report copied — paste it into a bug report.');
    } catch (error: any) {
      Alert.alert('Copy Failed', error?.message || String(error));
    }
  };

  const getDownloadFormatLabel = (format: DownloadFormat): string => {
    switch (format) {
      case 'm4b': return 'Single file';
      case 'mp3': return 'MP3 per chapter';
    }
  };

  const handleDownloadFormatPress = () => {
    Alert.alert(
      'Download Format',
      'How saved books are laid out. A book its store only offers in the other format is converted on your device, which takes longer.',
      [
        { text: 'Single file (M4B)', onPress: () => handleDownloadFormatChange('m4b') },
        { text: 'MP3 per chapter', onPress: () => handleDownloadFormatChange('mp3') },
        { text: 'Cancel', style: 'cancel' },
      ]
    );
  };

  const getAudibleQualityLabel = (quality: AudibleQuality): string => {
    switch (quality) {
      case 'standard': return 'Standard (AAC-LC)';
      case 'xhe': return 'xHE-AAC (original)';
      case 'spatial': return 'Spatial (Dolby)';
    }
  };

  const handleAudibleQualityPress = () => {
    const note = widevineCapable === false
      ? ` This device can't decrypt the higher renditions: ${widevineReason ?? 'no Widevine L1'}`
      : '';
    Alert.alert(
      'Audible Audio Quality',
      'Which rendition of an Audible book to download. xHE-AAC and Spatial are the versions the Audible app plays, kept exactly as Audible encoded them (Spatial keeps every channel); they are decrypted on this phone through its Widevine DRM and need the Single file format. Standard is the AAC-LC file, as before.' + note,
      [
        {
          text: getAudibleQualityLabel('xhe') + (downloadFormat === 'mp3' ? ' (needs Single file)' : ''),
          onPress: () => handleAudibleQualityChange('xhe'),
        },
        {
          text: getAudibleQualityLabel('spatial') + (downloadFormat === 'mp3' ? ' (needs Single file)' : ''),
          onPress: () => handleAudibleQualityChange('spatial'),
        },
        { text: getAudibleQualityLabel('standard'), onPress: () => handleAudibleQualityChange('standard') },
        { text: 'Cancel', style: 'cancel' },
      ],
    );
  };

  const handleAudibleQualityChange = async (value: AudibleQuality) => {
    setAudibleQuality(value);
    try {
      await ExpoRustBridge.setAudibleQuality?.(value);
    } catch (error: any) {
      console.error('[Settings] Failed to save Audible audio quality:', error);
      Alert.alert('Error', error?.message || 'Failed to update Audible audio quality');
      return;
    }
    if (value !== 'standard' && widevineCapable !== false) await offerAndroidSignIn(value);
  };

  /** Audible gives xHE-AAC and Spatial to Android registrations only: say so to an iPhone one. */
  const offerAndroidSignIn = async (value: AudibleQuality) => {
    try {
      const accounts = (await getAllAccounts(getDatabasePath(), 'audible')).filter(needsAndroidRegistration);
      if (accounts.length === 0) return;
      const names = accounts.map(formatAudibleAccountName).join(', ');
      Alert.alert(
        'Sign In Again as Android',
        `Audible offers ${getAudibleQualityLabel(value)} only to accounts registered as an Android phone, `
          + `and this is registered as an iPhone: ${names}.\n\n`
          + 'In Accounts, select it and tap Sign In Again with the same Amazon login. It is then registered '
          + 'as Android, and your library and downloads are kept. Until then its books download in Standard quality.',
        [
          { text: 'Not Now', style: 'cancel' },
          { text: 'Open Accounts', onPress: () => navigation.navigate('Accounts') },
        ],
      );
    } catch (error) {
      console.warn('[Settings] Could not check the Audible registrations:', error);
    }
  };

  const handleDownloadFormatChange = async (value: DownloadFormat) => {
    setDownloadFormat(value);
    try {
      await ExpoRustBridge.setDownloadFormat(value);
    } catch (error: any) {
      console.error('[Settings] Failed to save download format:', error);
      Alert.alert('Error', error.message || 'Failed to update download format');
    }
  };

  const getPodcastNamingPatternLabel = (pattern: PodcastNamingPattern): string => {
    switch (pattern) {
      case 'podcast_episode_folder': return 'Episode Folder';
      case 'podcast_flat_file': return 'Flat Episode Files';
    }
  };

  const getPodcastNamingPatternExample = (pattern: PodcastNamingPattern): string => {
    switch (pattern) {
      case 'podcast_episode_folder': return 'Podcast/2026-05-31 - Episode/2026-05-31 - Episode.mp3';
      case 'podcast_flat_file': return 'Podcast/2026-05-31 - Episode.mp3';
    }
  };

  const handlePodcastNamingPatternPress = () => {
    const options = [
      {
        label: 'Episode Folder',
        value: 'podcast_episode_folder' as PodcastNamingPattern,
        example: 'Podcast/2026-05-31 - Episode/2026-05-31 - Episode.mp3',
      },
      {
        label: 'Flat Episode Files',
        value: 'podcast_flat_file' as PodcastNamingPattern,
        example: 'Podcast/2026-05-31 - Episode.mp3',
      },
    ];

    Alert.alert(
      'Podcast Naming Pattern',
      'Choose how downloaded podcast episodes should be organized:',
      [
        ...options.map(opt => ({
          text: `${opt.label}\n${opt.example}`,
          onPress: () => handlePodcastNamingPatternChange(opt.value),
        })),
        { text: 'Cancel', style: 'cancel' },
      ]
    );
  };

  const handlePodcastNamingPatternChange = async (value: PodcastNamingPattern) => {
    setPodcastNamingPattern(value);

    try {
      await ExpoRustBridge.setPodcastNamingPattern(value);
      await saveSettings(PODCAST_NAMING_PATTERN_KEY, value);
      console.log(`[Settings] Podcast naming pattern changed to: ${value}`);
      Alert.alert('Success', `Podcast naming pattern updated to: ${getPodcastNamingPatternLabel(value)}\n\n${getPodcastNamingPatternExample(value)}`);
    } catch (error: any) {
      console.error('[Settings] Failed to save podcast naming pattern:', error);
      Alert.alert('Error', error.message || 'Failed to update podcast naming pattern');
    }
  };

  const getDisplayPath = (path: string | null): string => {
    if (!path) return 'Not set';

    // For Android SAF URIs, extract the readable part
    if (path.includes('content://')) {
      // Extract the last part of the URI for display
      const parts = path.split('%2F');
      const lastPart = parts[parts.length - 1];
      return decodeURIComponent(lastPart || 'Selected directory');
    }

    return path;
  };

  const handleExportDatabase = async () => {
    try {
      const dbPath = getDatabasePath();
      const fileName = `librisync-database-${new Date().toISOString().slice(0, 10)}.db`;
      const cacheFile = new File(Paths.cache, fileName);

      // VACUUM INTO produces a single consistent snapshot of the live database
      exportDatabase(dbPath, cacheFile.uri.replace(/^file:\/\//, ''));

      const directory = await pickDirectory();
      if (!directory) {
        cacheFile.delete();
        return;
      }
      const destFile = directory.createFile(fileName, 'application/x-sqlite3');
      destFile.write(await cacheFile.bytes(), {});
      cacheFile.delete();

      Alert.alert('Export Complete', `Database saved as ${fileName}`);
    } catch (error: any) {
      const message = error?.message || String(error);
      if (message.toLowerCase().includes('cancel')) return;
      console.error('[Settings] Database export failed:', error);
      Alert.alert('Export Failed', message);
    }
  };

  const handleImportDatabase = async () => {
    try {
      const picked = await DocumentPicker.getDocumentAsync({
        copyToCacheDirectory: true,
        multiple: false,
      });
      if (picked.canceled || !picked.assets?.[0]?.uri) return;

      const sourceFile = new File(picked.assets[0].uri);
      const header = (await sourceFile.bytes()).slice(0, 15);
      const isSqlite = String.fromCharCode(...header) === 'SQLite format 3';
      if (!isSqlite) {
        Alert.alert('Import Failed', 'The selected file is not a SQLite database.');
        return;
      }

      Alert.alert(
        'Import Database',
        'This replaces your current library database with the selected file. Downloads on disk are kept.\n\nAre you sure?',
        [
          { text: 'Cancel', style: 'cancel' },
          {
            text: 'Import',
            style: 'destructive',
            onPress: async () => {
              try {
                for (const dbFile of getDatabaseFiles()) {
                  if (dbFile.exists) {
                    await dbFile.delete();
                  }
                }
                sourceFile.copy(new File(Paths.document, 'audible.db'));
                Alert.alert('Import Complete', 'Database imported. Your library will reload.');
              } catch (error: any) {
                console.error('[Settings] Database import failed:', error);
                Alert.alert('Import Failed', error?.message || String(error));
              }
            },
          },
        ],
      );
    } catch (error: any) {
      const message = error?.message || String(error);
      if (message.toLowerCase().includes('cancel')) return;
      console.error('[Settings] Database import failed:', error);
      Alert.alert('Import Failed', message);
    }
  };

  const handleDeleteDatabase = () => {
    Alert.alert(
      'Delete Database',
      'This will delete all synced library data. You will need to sync again from your Audible account.\n\nAre you sure?',
      [
        { text: 'Cancel', style: 'cancel' },
        {
          text: 'Delete',
          style: 'destructive',
          onPress: async () => {
            try {
              console.log('[Settings] Deleting database files...');

              for (const dbFile of getDatabaseFiles()) {
                console.log('[Settings] Database file exists:', dbFile.name, dbFile.exists);
                if (dbFile.exists) {
                  await dbFile.delete();
                  console.log('[Settings] Deleted database file:', dbFile.name);
                }
              }

              Alert.alert(
                'Success',
                'Database deleted successfully. Go to the Account tab to sync your library again.',
              );
              console.log('[Settings] Database deletion complete');
            } catch (error: any) {
              console.error('[Settings] Failed to delete database:', error);
              Alert.alert('Error', error.message || 'Failed to delete database');
            }
          },
        },
      ],
    );
  };

  const handleGitHubPress = async () => {
    const url = 'https://github.com/Promises/LibriSync';
    try {
        await Linking.openURL(url);
    } catch (error) {
      console.error('[Settings] Failed to open GitHub link:', error);
      Alert.alert('Error', 'Failed to open GitHub link');
    }
  };

  return (
    <SafeAreaView style={styles.container} edges={['top', 'left', 'right']}>
      <ScrollView contentContainerStyle={styles.content}>
        <Text style={styles.title}>Settings</Text>

        {isServerModeEnabled() && <ServerSettingsSection navigation={navigation} />}

        <View style={styles.section}>
          <Text style={styles.sectionTitle}>Storage</Text>

          <TouchableOpacity
            style={styles.settingItem}
            onPress={() => navigation.navigate('Downloads')}
            accessibilityRole="button"
          >
            <View style={styles.settingInfo}>
              <Text style={styles.settingLabel}>Downloads</Text>
              <Text style={styles.settingDescription}>
                {activeDownloads > 0
                  ? `${activeDownloads} in progress`
                  : 'Progress, and what downloaded or failed this week'}
              </Text>
            </View>
            <Ionicons name="chevron-forward" size={20} color={colors.textSecondary} />
          </TouchableOpacity>

          <View style={styles.settingItem}>
            <View style={styles.settingInfo}>
              <Text style={styles.settingLabel}>Download Directory</Text>
              <Text style={styles.settingValue} numberOfLines={1}>
                {getDisplayPath(downloadPath)}
              </Text>
            </View>
            <TouchableOpacity
              style={styles.button}
              onPress={handleChooseDirectory}
              disabled={isLoading}
            >
              <Text style={styles.buttonText}>Choose</Text>
            </TouchableOpacity>
          </View>
          {downloadPath && (
            <Text style={styles.settingHint}>
              Full path: {downloadPath}
            </Text>
          )}

          {Platform.OS === 'android' && (
            <View style={styles.settingItem}>
              <TouchableOpacity
                style={styles.settingInfo}
                onPress={openScanDetails}
                accessibilityRole="button"
                accessibilityHint="Shows what the last scan found"
              >
                <Text style={styles.settingLabel}>Scan Download Folder</Text>
                <Text style={styles.settingDescription}>
                  Find books already in the folder, and notice downloads that were deleted.
                  Files are never changed.
                </Text>
                <Text style={styles.settingMeta}>{formatLastScan()}</Text>
                <View style={styles.detailsLinkRow}>
                  <Text style={styles.detailsLinkText}>View details</Text>
                  <Ionicons name="chevron-forward" size={14} color={colors.accent} />
                </View>
              </TouchableOpacity>
              <TouchableOpacity
                style={styles.button}
                onPress={() => scanDownloadFolder('manual')}
                disabled={isLoading || scanning || !downloadPath}
                accessibilityRole="button"
                accessibilityState={{ busy: scanning, disabled: isLoading || scanning || !downloadPath }}
              >
                {scanning ? (
                  <ActivityIndicator size="small" color={colors.accent} />
                ) : (
                  <Text style={styles.buttonText}>Scan</Text>
                )}
              </TouchableOpacity>
            </View>
          )}

          {Platform.OS === 'android' && (
            <View style={styles.settingItem}>
              <View style={styles.settingInfo}>
                <Text style={styles.settingLabel}>Update Tags in Downloads</Text>
                <Text style={styles.settingDescription}>
                  Add each book's store and ID to its downloaded M4B files, so a scan can recognise
                  them. Only the tags change.
                </Text>
                <Text style={styles.settingMeta}>{formatLastTagUpdate()}</Text>
              </View>
              <TouchableOpacity
                style={styles.button}
                onPress={confirmUpdateTags}
                disabled={isLoading || updatingTags || scanning || !downloadPath}
                accessibilityRole="button"
                accessibilityState={{ busy: updatingTags, disabled: isLoading || updatingTags || scanning || !downloadPath }}
              >
                {updatingTags ? (
                  <ActivityIndicator size="small" color={colors.accent} />
                ) : (
                  <Text style={styles.buttonText}>Update</Text>
                )}
              </TouchableOpacity>
            </View>
          )}

          <View style={styles.settingItem}>
            <View style={styles.settingInfo}>
              <Text style={styles.settingLabel}>File Naming Pattern</Text>
              <Text style={styles.settingDescription}>
                How downloaded audiobooks should be organized
              </Text>
              <Text style={styles.settingHint}>
                Example: {getNamingPatternExample(namingPattern)}
              </Text>
            </View>
            <TouchableOpacity
              style={styles.button}
              onPress={handleNamingPatternPress}
              disabled={isLoading}
            >
              <Text style={styles.buttonText}>{getNamingPatternLabel(namingPattern)}</Text>
            </TouchableOpacity>
          </View>

          <View style={styles.settingItem}>
            <View style={styles.settingInfo}>
              <Text style={styles.settingLabel}>Podcast Naming Pattern</Text>
              <Text style={styles.settingDescription}>
                How downloaded podcast episodes should be organized
              </Text>
              <Text style={styles.settingHint}>
                Example: {getPodcastNamingPatternExample(podcastNamingPattern)}
              </Text>
            </View>
            <TouchableOpacity
              style={styles.button}
              onPress={handlePodcastNamingPatternPress}
              disabled={isLoading}
            >
              <Text style={styles.buttonText}>{getPodcastNamingPatternLabel(podcastNamingPattern)}</Text>
            </TouchableOpacity>
          </View>

          <View style={styles.settingItem}>
            <View style={styles.settingInfo}>
              <Text style={styles.settingLabel}>Validate Downloads</Text>
              <Text style={styles.settingDescription}>
                Decode each finished book end to end to catch corruption. Turning it off saves
                a few minutes on large audiobooks.
              </Text>
            </View>
            <Switch
              value={validateDownloads}
              onValueChange={handleValidateDownloadsChange}
              disabled={isLoading}
              trackColor={{ false: colors.border, true: colors.accentDim }}
              thumbColor={validateDownloads ? colors.accent : colors.textSecondary}
            />
          </View>

          <View style={styles.settingItem}>
            <View style={styles.settingInfo}>
              <Text style={styles.settingLabel}>Download Mode</Text>
              <Text style={styles.settingDescription}>
                Run simultaneous downloads in parallel, or one at a time.
              </Text>
            </View>
            <TouchableOpacity
              style={styles.button}
              onPress={handleDownloadModePress}
              disabled={isLoading}
            >
              <Text style={styles.buttonText}>{getDownloadModeLabel(downloadMode)}</Text>
            </TouchableOpacity>
          </View>

          <View style={styles.settingItem}>
            <View style={styles.settingInfo}>
              <Text style={styles.settingLabel}>Download Format</Text>
              <Text style={styles.settingDescription}>
                Save each book as one file, or as a folder of MP3s split by chapter.
                Applies to every store.
              </Text>
            </View>
            <TouchableOpacity
              style={styles.button}
              onPress={handleDownloadFormatPress}
              disabled={isLoading}
            >
              <Text style={styles.buttonText}>{getDownloadFormatLabel(downloadFormat)}</Text>
            </TouchableOpacity>
          </View>

          <View style={styles.settingItem}>
            <View style={styles.settingInfo}>
              <Text style={styles.settingLabel}>Audible Audio Quality</Text>
              <Text style={styles.settingDescription}>
                Which rendition of an Audible book to save. xHE-AAC and Spatial are the
                Audible app's own versions, decrypted on this phone and kept exactly as
                encoded. Standard is the AAC-LC file.
                {widevineCapable === false ? ' This device cannot decrypt the higher renditions.' : ''}
              </Text>
            </View>
            <TouchableOpacity
              style={styles.button}
              onPress={handleAudibleQualityPress}
              disabled={isLoading}
            >
              <Text style={styles.buttonText}>{getAudibleQualityLabel(audibleQuality)}</Text>
            </TouchableOpacity>
          </View>

          <View style={styles.settingItem}>
            <View style={styles.settingInfo}>
              <Text style={styles.settingLabel}>Smart Audiobook Player Cover</Text>
              <Text style={styles.settingDescription}>
                Save EmbeddedCover.jpg (500x500) for Smart Audiobook Player compatibility
              </Text>
            </View>
            <Switch
              value={smartPlayerCover}
              onValueChange={handleSmartPlayerCoverChange}
              trackColor={{ false: colors.border, true: colors.accentDim }}
              thumbColor={smartPlayerCover ? colors.accent : colors.textSecondary}
            />
          </View>
        </View>

        <View style={styles.section}>
          <Text style={styles.sectionTitle}>Library Sync</Text>

          <View style={styles.settingItem}>
            <View style={styles.settingInfo}>
              <Text style={styles.settingLabel}>Sync Frequency</Text>
              <Text style={styles.settingDescription}>
                How often to automatically sync your library from Audible
              </Text>
            </View>
            <TouchableOpacity
              style={styles.button}
              onPress={handleSyncFrequencyPress}
              disabled={isLoading}
            >
              <Text style={styles.buttonText}>{getSyncFrequencyLabel(syncFrequency)}</Text>
            </TouchableOpacity>
          </View>

          <View style={styles.settingItem}>
            <View style={styles.settingInfo}>
              <Text style={styles.settingLabel}>Sync on Wi-Fi only</Text>
              <Text style={styles.settingDescription}>
                Only sync library when connected to Wi-Fi
              </Text>
            </View>
            <Switch
              value={syncWifiOnly}
              onValueChange={handleSyncWifiOnlyChange}
              trackColor={{ false: colors.border, true: colors.accentDim }}
              thumbColor={syncWifiOnly ? colors.accent : colors.textSecondary}
              disabled={syncFrequency === 'manual'}
            />
          </View>

          <View style={styles.settingItem}>
            <View style={styles.settingInfo}>
              <Text style={styles.settingLabel}>Auto Token Refresh</Text>
              <Text style={styles.settingDescription}>
                Periodic backup check (daily). Tokens auto-refresh before each API call.
              </Text>
            </View>
            <Switch
              value={autoTokenRefresh}
              onValueChange={handleAutoTokenRefreshChange}
              trackColor={{ false: colors.border, true: colors.accentDim }}
              thumbColor={autoTokenRefresh ? colors.accent : colors.textSecondary}
            />
          </View>

          <View style={styles.settingItem}>
            <View style={styles.settingInfo}>
              <Text style={styles.settingLabel}>Auto-Download New Books</Text>
              <Text style={styles.settingDescription}>
                After a library sync, automatically download books that aren't downloaded yet (Wi-Fi only)
              </Text>
            </View>
            <Switch
              value={autoDownload}
              onValueChange={handleAutoDownloadChange}
              trackColor={{ false: colors.border, true: colors.accentDim }}
              thumbColor={autoDownload ? colors.accent : colors.textSecondary}
            />
          </View>

          <View style={styles.settingItem}>
            <View style={styles.settingInfo}>
              <Text style={styles.settingLabel}>Daily Auto-Download Limit</Text>
              <Text style={styles.settingDescription}>
                The most books auto-download starts in any 24 hours, so a large backlog
                doesn't run into Audible's download throttle. Off means no limit.
              </Text>
            </View>
            <OptionStepper
              options={DAILY_DOWNLOAD_LIMIT_OPTIONS}
              value={dailyDownloadLimit}
              onChange={handleDailyDownloadLimitChange}
              format={formatDailyDownloadLimit}
              disabled={isLoading}
              accessibilityLabel="Daily auto-download limit"
            />
          </View>

          <View style={styles.settingItem}>
            <View style={styles.settingInfo}>
              <Text style={styles.settingLabel}>Include Podcasts</Text>
              <Text style={styles.settingDescription}>
                Show podcasts, periodicals, and episodes in the library
              </Text>
            </View>
            <Switch
              value={includePodcasts}
              onValueChange={handleIncludePodcastsChange}
              trackColor={{ false: colors.border, true: colors.accentDim }}
              thumbColor={includePodcasts ? colors.accent : colors.textSecondary}
            />
          </View>

          <View style={styles.settingItem}>
            <View style={styles.settingInfo}>
              <Text style={styles.settingLabel}>Import Audible Plus Titles</Text>
              <Text style={styles.settingDescription}>
                Include Audible Plus catalogue titles when syncing Audible. Turn off to import
                only books you own. Applies from the next sync.
              </Text>
            </View>
            <Switch
              value={importPlusTitles}
              onValueChange={handleImportPlusTitlesChange}
              disabled={isLoading}
              trackColor={{ false: colors.border, true: colors.accentDim }}
              thumbColor={importPlusTitles ? colors.accent : colors.textSecondary}
            />
          </View>

          <TouchableOpacity
            style={[styles.button, styles.dangerButton]}
            onPress={handleStopAll}
          >
            <Text style={[styles.buttonText, styles.dangerButtonText]}>Stop All Downloads</Text>
          </TouchableOpacity>
          <Text style={styles.dangerDescription}>
            Cancel all downloads, or all running processes. Cleans up partial files and tasks.
          </Text>
        </View>

        <View style={styles.section}>
          <Text style={styles.sectionTitle}>Providers</Text>
          <Text style={styles.settingDescription}>
            Turn off a store to hide it from Add Account (LibriVox: the Browse button).
            Accounts you've added and books you've downloaded are kept.
          </Text>

          {BOOK_SOURCES.map((source) => (
            <View key={source.id} style={styles.settingItem}>
              <View style={styles.settingInfo}>
                <Text style={styles.settingLabel}>{source.name}</Text>
                <Text style={styles.settingDescription}>{source.description}</Text>
              </View>
              <Switch
                value={providers[source.id]}
                onValueChange={(value) => setProvider(source.id, value)}
                trackColor={{ false: colors.border, true: colors.accentDim }}
                thumbColor={providers[source.id] ? colors.accent : colors.textSecondary}
              />
            </View>
          ))}
        </View>

        <View style={styles.section}>
          <Text style={styles.sectionTitle}>Diagnostics</Text>

          <View style={styles.settingItem}>
            <View style={styles.settingInfo}>
              <Text style={styles.settingLabel}>Last Sync Report</Text>
              <Text style={styles.settingDescription}>
                Page-by-page detail of the most recent library sync. Copy it into a bug
                report if books are missing.
              </Text>
            </View>
            <TouchableOpacity
              style={styles.button}
              onPress={handleCopySyncReport}
              disabled={isLoading}
            >
              <Text style={styles.buttonText}>Copy</Text>
            </TouchableOpacity>
          </View>
        </View>

        <View style={styles.section}>
          <Text style={styles.sectionTitle}>Database</Text>

          <View style={styles.settingItem}>
            <View style={styles.settingInfo}>
              <Text style={styles.settingLabel}>Export Database</Text>
              <Text style={styles.settingDescription}>
                Save a backup copy of the library database
              </Text>
            </View>
            <TouchableOpacity style={styles.button} onPress={handleExportDatabase}>
              <Text style={styles.buttonText}>Export</Text>
            </TouchableOpacity>
          </View>

          <View style={styles.settingItem}>
            <View style={styles.settingInfo}>
              <Text style={styles.settingLabel}>Import Database</Text>
              <Text style={styles.settingDescription}>
                Restore the library from an exported backup
              </Text>
            </View>
            <TouchableOpacity style={styles.button} onPress={handleImportDatabase}>
              <Text style={styles.buttonText}>Import</Text>
            </TouchableOpacity>
          </View>

          <TouchableOpacity
            style={[styles.button, styles.dangerButton]}
            onPress={handleDeleteDatabase}
          >
            <Text style={[styles.buttonText, styles.dangerButtonText]}>
              Delete Database
            </Text>
          </TouchableOpacity>
          <Text style={styles.dangerDescription}>
            Removes all synced library data. You'll need to sync again from Account tab.
          </Text>
        </View>

        <View style={styles.section}>
          <Text style={styles.sectionTitle}>About</Text>

          <TouchableOpacity
            style={[styles.card, updateInfo && styles.updateCard]}
            onPress={updateInfo ? () => Linking.openURL(updateInfo.downloadUrl) : handleVersionTap}
            activeOpacity={0.7}
          >
            <Text style={styles.cardLabel}>Version</Text>
            <Text style={styles.cardValue}>
              {Constants.expoConfig?.version || '0.0.1'}
            </Text>
            {updateInfo && (
              <>
                <Text style={styles.updateText}>
                  Update available: v{updateInfo.latestVersion}
                </Text>
                <Text style={styles.updateLink}>
                  Tap to download
                </Text>
              </>
            )}
          </TouchableOpacity>

          <View style={styles.card}>
            <Text style={styles.cardLabel}>Based on</Text>
            <Text style={styles.cardValue}>Libation</Text>
            <Text style={styles.cardDescription}>
              React Native port of Libation Audible client
            </Text>
          </View>

          <TouchableOpacity
            style={styles.card}
            onPress={handleGitHubPress}
            activeOpacity={0.7}
          >
            <Text style={styles.cardLabel}>Source Code</Text>
            <Text style={[styles.cardValue, styles.linkText]}>
              github.com/Promises/LibriSync
            </Text>
            <Text style={styles.cardDescription}>
              View source code and contribute on GitHub
            </Text>
          </TouchableOpacity>
        </View>
      </ScrollView>
    </SafeAreaView>
  );
}

// Styles factory function
const createStyles = (theme: Theme) => ({
  container: {
    flex: 1,
    backgroundColor: theme.colors.background,
  },
  content: {
    padding: theme.spacing.lg,
    flexGrow: 1,
  },
  title: {
    ...theme.typography.title,
    marginBottom: theme.spacing.lg,
  },
  section: {
    marginBottom: theme.spacing.xl,
  },
  sectionTitle: {
    ...theme.typography.subtitle,
    marginBottom: theme.spacing.md,
  },
  settingItem: {
    flexDirection: 'row' as const,
    justifyContent: 'space-between' as const,
    alignItems: 'center' as const,
    backgroundColor: theme.colors.backgroundSecondary,
    padding: theme.spacing.md,
    borderRadius: 8,
    marginBottom: theme.spacing.sm,
    borderWidth: 1,
    borderColor: theme.colors.border,
  },
  settingInfo: {
    flex: 1,
    marginRight: theme.spacing.md,
  },
  settingLabel: {
    ...theme.typography.body,
    fontWeight: '600' as const,
    marginBottom: theme.spacing.xs,
  },
  settingValue: {
    ...theme.typography.caption,
    fontFamily: 'monospace',
  },
  settingDescription: {
    ...theme.typography.caption,
  },
  settingMeta: {
    ...theme.typography.caption,
    marginTop: theme.spacing.xs,
    color: theme.colors.textSecondary,
  },
  detailsLinkRow: {
    flexDirection: 'row' as const,
    alignItems: 'center' as const,
    marginTop: theme.spacing.xs,
  },
  detailsLinkText: {
    ...theme.typography.caption,
    color: theme.colors.accent,
    fontWeight: '600' as const,
  },
  settingHint: {
    ...theme.typography.caption,
    marginTop: theme.spacing.xs,
    marginLeft: theme.spacing.md,
    fontFamily: 'monospace',
    fontSize: 11,
  },
  button: {
    backgroundColor: theme.colors.backgroundTertiary,
    paddingHorizontal: theme.spacing.md,
    paddingVertical: theme.spacing.sm,
    borderRadius: 6,
    borderWidth: 1,
    borderColor: theme.colors.border,
  },
  buttonText: {
    ...theme.typography.body,
    fontSize: 14,
  },
  card: {
    backgroundColor: theme.colors.backgroundSecondary,
    padding: theme.spacing.md,
    borderRadius: 8,
    marginBottom: theme.spacing.sm,
    borderWidth: 1,
    borderColor: theme.colors.border,
  },
  cardLabel: {
    ...theme.typography.caption,
    marginBottom: theme.spacing.xs,
  },
  cardValue: {
    ...theme.typography.body,
    fontWeight: '600' as const,
    marginBottom: theme.spacing.xs,
  },
  cardDescription: {
    ...theme.typography.caption,
  },
  linkText: {
    color: theme.colors.accent,
  },
  updateCard: {
    borderColor: theme.colors.success,
  },
  updateText: {
    ...theme.typography.caption,
    color: theme.colors.success,
    fontWeight: '600' as const,
    marginTop: theme.spacing.xs,
  },
  updateLink: {
    ...theme.typography.caption,
    color: theme.colors.accent,
    marginTop: 2,
  },
  dangerButton: {
    backgroundColor: theme.colors.backgroundSecondary,
    borderColor: theme.colors.error,
  },
  dangerButtonText: {
    color: theme.colors.error,
  },
  dangerDescription: {
    ...theme.typography.caption,
    marginTop: theme.spacing.xs,
    color: theme.colors.textSecondary,
    textAlign: 'center' as const,
  },
  spacer: {
    height: theme.spacing.md,
  },
});
