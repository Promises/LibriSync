import React, { createContext, useContext, useState, useEffect, useCallback } from 'react';
import * as SecureStore from 'expo-secure-store';
import { getDatabasePath } from '../utils/appPaths';
import { refreshClientProfiles, type StoreProviderId } from '../../modules/expo-rust-bridge';

const PROVIDERS_KEY = 'enabled_providers';

/**
 * Which stores the app offers: in the Add Account picker, and LibriVox's Browse button.
 * Turning one off doesn't touch accounts already added or books already downloaded.
 */
export type EnabledProviders = Record<StoreProviderId, boolean>;

interface ProvidersContextValue {
  providers: EnabledProviders;
  /** Rust has finished checking the stored and published client profiles for this launch. */
  profilesChecked: boolean;
  setProvider: (provider: StoreProviderId, enabled: boolean) => void;
}

const defaultProviders: EnabledProviders = {
  audible: true,
  librivox: true,
  librofm: true,
  chirp: true,
  audiobooksdotcom: true,
};

const ProvidersContext = createContext<ProvidersContextValue>({
  providers: defaultProviders,
  profilesChecked: false,
  setProvider: () => {},
});

export function ProvidersProvider({ children }: { children: React.ReactNode }) {
  const [providers, setProviders] = useState<EnabledProviders>(defaultProviders);
  const [profilesChecked, setProfilesChecked] = useState(false);

  // A cached file can change the sign-in choices and account warnings even when
  // the daily fetch isn't due or the phone is offline.
  useEffect(() => {
    refreshClientProfiles(getDatabasePath())
      .then(({ fetched, changed, profiles }) => {
        if (fetched) {
          console.log(`[App] Client profiles ${changed ? 'updated' : 'unchanged'} (issued ${profiles.issued})`);
        }
      })
      .catch((error) => console.warn('[App] Client profiles check failed:', error))
      .finally(() => setProfilesChecked(true));
  }, []);

  useEffect(() => {
    SecureStore.getItemAsync(PROVIDERS_KEY).then(value => {
      if (value) {
        try {
          // Saved before a store existed: it is missing from the JSON and starts enabled.
          setProviders({ ...defaultProviders, ...JSON.parse(value) });
        } catch {}
      }
    });
  }, []);

  const setProvider = useCallback((provider: StoreProviderId, enabled: boolean) => {
    setProviders(prev => {
      const next = { ...prev, [provider]: enabled };
      // Keep at least one store on, or the app would have nothing to offer.
      if (!Object.values(next).some(Boolean)) return prev;

      SecureStore.setItemAsync(PROVIDERS_KEY, JSON.stringify(next));
      return next;
    });
  }, []);

  return (
    <ProvidersContext.Provider value={{ providers, setProvider, profilesChecked }}>
      {children}
    </ProvidersContext.Provider>
  );
}

export function useProviders() {
  return useContext(ProvidersContext);
}
