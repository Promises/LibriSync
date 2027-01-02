const { withAndroidManifest } = require('expo/config-plugins');

/**
 * Make the storage providers the app can be given a folder from visible to it.
 *
 * Android 11 filters package visibility. A persisted SAF URI grant survives an app
 * update, but the provider's package is not automatically visible again, so the app
 * can hold a valid grant and still fail to resolve the provider (`Failed to find
 * provider info`). Declaring a provider here lets LibriSync use an already-granted
 * folder after an update, without making the user pick it again.
 *
 * Options:
 * - `packages`: Android package names, for providers the app needs to see.
 * - `authorities`: provider authorities, when a narrower query is wanted.
 */
module.exports = function withProviderQueries(config, options = {}) {
  const packages = Array.isArray(options.packages) ? options.packages : [];
  const authorities = Array.isArray(options.authorities) ? options.authorities : [];

  return withAndroidManifest(config, (config) => {
    const manifest = config.modResults.manifest;
    const queries = (manifest.queries = manifest.queries || []);

    for (const packageName of packages) {
      const declared = queries.some((query) =>
        query.package?.some((pkg) => pkg.$['android:name'] === packageName)
      );
      if (!declared) {
        queries.push({ package: [{ $: { 'android:name': packageName } }] });
      }
    }

    for (const authority of authorities) {
      const declared = queries.some((query) =>
        query.provider?.some((provider) => provider.$['android:authorities'] === authority)
      );
      if (!declared) {
        queries.push({ provider: [{ $: { 'android:authorities': authority } }] });
      }
    }

    return config;
  });
};
