import React, { useState, useEffect } from 'react';
import { Alert, Linking } from 'react-native';
import {
  NavigationContainer,
  type LinkingOptions,
  type NavigatorScreenParams,
} from '@react-navigation/native';
import { createBottomTabNavigator } from '@react-navigation/bottom-tabs';
import { createNativeStackNavigator } from '@react-navigation/native-stack';
import { Ionicons } from '@expo/vector-icons';
import Constants from 'expo-constants';
import * as SecureStore from 'expo-secure-store';
import { useTheme } from '../styles/theme';
import { checkForUpdate, isGithubReleaseBuild } from '../utils/versionCheck';
import { isServerModeEnabled } from '../config/serverMode';

import LibraryScreen from '../screens/LibraryScreen';
import DownloadsScreen from '../screens/DownloadsScreen';
import DownloadScanScreen from '../screens/DownloadScanScreen';
import AccountsScreen from '../screens/AccountsScreen';
import LibriVoxBrowseScreen from '../screens/LibriVoxBrowseScreen';
import SettingsScreen from '../screens/SettingsScreen';
import TaskDebugScreen from '../screens/TaskDebugScreen';
import ServerLibraryScreen from '../screens/server/ServerLibraryScreen';
import ServerAccountsScreen from '../screens/server/ServerAccountsScreen';
import ConnectServerScreen from '../screens/server/ConnectServerScreen';
import PairScreen, { type PairScreenParams } from '../screens/server/PairScreen';
import { useServer } from '../services/server/ServerContext';

const Tab = createBottomTabNavigator();
const AccountsStack = createNativeStackNavigator();
const SettingsStack = createNativeStackNavigator();
const DEBUG_MODE_KEY = 'debug_mode_enabled';

/** Build-time: with the flag off, none of the connected-mode screens are registered. */
const SERVER_MODE = isServerModeEnabled();

/**
 * In-app links. `librisync://downloads` — what tapping a download notification opens —
 * lands on Settings → Downloads with Settings underneath, so Back still leads somewhere.
 * `librisync://pair?url=…&code=…` — a LibriSync Server's pairing QR code — opens
 * Settings → Pair with the query as params, in builds with connected mode only.
 * The scheme is declared in app.config.js.
 */
type SettingsStackParamList = {
  SettingsMain: undefined;
  Downloads: undefined;
  DownloadScan: undefined;
  // Connected mode (registered only when the build has server mode).
  ConnectServer: undefined;
  Pair: PairScreenParams;
};
type RootTabParamList = {
  Library: undefined;
  Accounts: undefined;
  Settings: NavigatorScreenParams<SettingsStackParamList>;
  Debug: undefined;
};

const linking: LinkingOptions<RootTabParamList> = {
  prefixes: ['librisync://'],
  config: {
    screens: {
      Settings: {
        initialRouteName: 'SettingsMain',
        screens: {
          SettingsMain: 'settings',
          Downloads: 'downloads',
          ...(isServerModeEnabled() ? { Pair: 'pair' } : {}),
        },
      },
    },
  },
};

/** Connected to a server, the Library tab shows the server's library instead of the phone's. */
function LibraryTab(props: any) {
  const { connection, loading } = useServer();
  // Don't flash (and start loading) the phone's library while the connection is read.
  if (SERVER_MODE && loading) return null;
  return SERVER_MODE && connection ? <ServerLibraryScreen {...props} /> : <LibraryScreen {...props} />;
}

/** Likewise the accounts: the server's store accounts, not the phone's (which are paused). */
function AccountsListScreen(props: any) {
  const { connection, loading } = useServer();
  if (SERVER_MODE && loading) return null;
  return SERVER_MODE && connection ? <ServerAccountsScreen {...props} /> : <AccountsScreen {...props} />;
}

/**
 * One unified Accounts screen for every provider, with LibriVox — which needs no
 * account — pushed on top as a browse destination from the header action.
 *
 * Both screens draw their own headers, hence `headerShown: false` throughout.
 */
function AccountsStackScreen() {
  return (
    <AccountsStack.Navigator screenOptions={{ headerShown: false }}>
      <AccountsStack.Screen name="AccountsList" component={AccountsListScreen} />
      <AccountsStack.Screen name="LibriVoxBrowse" component={LibriVoxBrowseScreen} />
    </AccountsStack.Navigator>
  );
}

/**
 * Settings, with Downloads pushed from its top row and the download folder scan's details
 * from Storage. Every screen draws its own header.
 */
function SettingsStackScreen() {
  return (
    <SettingsStack.Navigator screenOptions={{ headerShown: false }}>
      <SettingsStack.Screen name="SettingsMain" component={SettingsScreen} />
      <SettingsStack.Screen name="Downloads" component={DownloadsScreen} />
      <SettingsStack.Screen name="DownloadScan" component={DownloadScanScreen} />
      {SERVER_MODE && (
        <>
          <SettingsStack.Screen name="ConnectServer" component={ConnectServerScreen} />
          <SettingsStack.Screen name="Pair" component={PairScreen} />
        </>
      )}
    </SettingsStack.Navigator>
  );
}

export default function AppNavigator() {
  const { colors } = useTheme();
  const [enableDebugScreen, setEnableDebugScreen] = useState<boolean>(
    Constants.expoConfig?.extra?.enableDebugScreen ?? __DEV__
  );

  // Check if debug mode is enabled/disabled via SecureStore (secret activation/deactivation)
  useEffect(() => {
    const checkDebugMode = async () => {
      try {
        const debugEnabled = await SecureStore.getItemAsync(DEBUG_MODE_KEY);
        if (debugEnabled === 'true') {
          setEnableDebugScreen(true);
        } else if (debugEnabled === 'false') {
          setEnableDebugScreen(false);
        }
      } catch (error) {
        console.error('[AppNavigator] Failed to check debug mode:', error);
      }
    };
    checkDebugMode();
  }, []);

  // Check for app updates on GitHub release builds
  useEffect(() => {
    if (!isGithubReleaseBuild()) return;

    const checkUpdate = async () => {
      const update = await checkForUpdate();
      if (update?.isUpdateAvailable) {
        Alert.alert(
          'Update Available',
          `A new version of LibriSync is available.\n\nCurrent: v${update.currentVersion}\nLatest: v${update.latestVersion}`,
          [
            { text: 'Later', style: 'cancel' },
            {
              text: 'Download',
              onPress: () => Linking.openURL(update.downloadUrl),
            },
          ],
        );
      }
    };
    checkUpdate();
  }, []);

  return (
    <NavigationContainer linking={linking}>
      <Tab.Navigator
        screenOptions={{
          tabBarStyle: {
            backgroundColor: colors.backgroundSecondary,
            borderTopColor: colors.border,
            borderTopWidth: 1,
          },
          tabBarActiveTintColor: colors.accent,
          tabBarInactiveTintColor: colors.textSecondary,
          headerStyle: {
            backgroundColor: colors.backgroundSecondary,
            borderBottomColor: colors.border,
            borderBottomWidth: 1,
          },
          headerTintColor: colors.textPrimary,
          headerTitleStyle: {
            fontWeight: '600',
          },
        }}
      >
        <Tab.Screen
          name="Library"
          component={LibraryTab}
          options={{
            tabBarLabel: 'Library',
            headerShown: false,
            tabBarIcon: ({ color, size }) => (
              <Ionicons name="library" size={size} color={color} />
            ),
          }}
        />
        <Tab.Screen
          name="Accounts"
          component={AccountsStackScreen}
          options={{
            tabBarLabel: 'Accounts',
            headerShown: false,
            tabBarIcon: ({ color, size }) => (
              <Ionicons name="person" size={size} color={color} />
            ),
          }}
        />
        <Tab.Screen
          name="Settings"
          component={SettingsStackScreen}
          options={{
            tabBarLabel: 'Settings',
            headerShown: false,
            tabBarIcon: ({ color, size }) => (
              <Ionicons name="settings" size={size} color={color} />
            ),
          }}
        />
        {enableDebugScreen && (
          <Tab.Screen
            name="Debug"
            component={TaskDebugScreen}
            options={{
              tabBarLabel: 'Debug',
              headerShown: false,
              tabBarIcon: ({ color, size }) => (
                <Ionicons name="bug" size={size} color={color} />
              ),
            }}
          />
        )}
      </Tab.Navigator>
    </NavigationContainer>
  );
}
