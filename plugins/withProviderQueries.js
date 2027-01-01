const { withAndroidManifest } = require('expo/config-plugins');

/**
 * Make the storage providers the app can be given a folder from visible to it.
 *
 * Android 11 filters package visibility. A persisted SAF URI grant survives an app
 * update, but the provider's package is not automatically visible again, so the app
 * can hold a valid grant and still fail to resolve the provider (`Failed to find
 * provider info`). Declaring RSAF here lets LibriSync use an already-granted folder
 * after an update, without making the user pick it again.
 */
module.exports = function withProviderQueries(config) {
  return withAndroidManifest(config, (config) => {
    const manifest = config.modResults.manifest;
    const queries = (manifest.queries = manifest.queries || []);
    const hasRsat = queries.some((query) =>
      query.package?.some((pkg) => pkg.$['android:name'] === 'com.chiller3.rsaf')
    );
    if (!hasRsat) {
      queries.push({ package: [{ $: { 'android:name': 'com.chiller3.rsaf' } }] });
    }
    return config;
  });
};
