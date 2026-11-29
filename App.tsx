import { StatusBar } from 'expo-status-bar';
import { useColorScheme } from 'react-native';
import React, { useEffect } from 'react';
import AppNavigator from './src/navigation/AppNavigator';
import ErrorBoundary from './src/components/ErrorBoundary';
import { ProvidersProvider } from './src/contexts/ProvidersContext';
import { refreshClientProfiles, startBackgroundService } from './modules/expo-rust-bridge';
import { getDatabasePath } from './src/utils/appPaths';
import { isServerModeEnabled } from './src/config/serverMode';
import { ServerProvider } from './src/services/server/ServerContext';
import { reconcileServerMode } from './src/services/server/connection';
import { startReconcileTriggers } from './src/services/reconcile';

/** Connected mode exists only in builds with the flag; elsewhere this is a pass-through. */
function ServerModeProvider({ children }: { children: React.ReactNode }) {
  return isServerModeEnabled() ? <ServerProvider>{children}</ServerProvider> : <>{children}</>;
}

export default function App() {
  const colorScheme = useColorScheme();

  // Start background service on app launch
  useEffect(() => {
    try {
      console.log('[App] Starting background service...');
      startBackgroundService();
      console.log('[App] Background service started successfully');
    } catch (error) {
      console.error('[App] Failed to start background service:', error);
    }
  }, []);

  // Align the native connected-mode state with this build and the stored connection
  // (also undoes a connection inherited by a build without connected mode). Then keep
  // recorded downloads in step with the download folder — daily in the background, on
  // coming to the foreground (at most every 6 h) and after connecting to a server —
  // started only once the native side knows whether the phone is connected.
  useEffect(() => {
    let active = true;
    let stopTriggers: (() => void) | undefined;
    reconcileServerMode()
      .catch((error) => console.warn('[App] Server mode check failed:', error))
      .finally(() => {
        if (active) stopTriggers = startReconcileTriggers();
      });
    return () => {
      active = false;
      stopTriggers?.();
    };
  }, []);

  // Pick up store User-Agent changes published since this build (at most daily).
  // Best effort: offline or a bad file leaves the current values in place.
  useEffect(() => {
    refreshClientProfiles(getDatabasePath())
      .then(({ fetched, changed, profiles }) => {
        if (fetched) {
          console.log(`[App] Client profiles ${changed ? 'updated' : 'unchanged'} (issued ${profiles.issued})`);
        }
      })
      .catch((error) => console.warn('[App] Client profiles check failed:', error));
  }, []);

  return (
    <ErrorBoundary>
      <ProvidersProvider>
        <ServerModeProvider>
          <AppNavigator />
          <StatusBar style={colorScheme === 'dark' ? 'light' : 'dark'} />
        </ServerModeProvider>
      </ProvidersProvider>
    </ErrorBoundary>
  );
}
