const { withAndroidManifest } = require('expo/config-plugins');

/**
 * Expo config plugin: allow plain-HTTP traffic in builds with connected mode.
 *
 * A LibriSync Server on the home network is often reached as `http://192.168.x.y:port`
 * rather than through an HTTPS reverse proxy. Android blocks cleartext by default
 * (API 28+), so connected mode needs `android:usesCleartextTraffic="true"` on
 * `<application>`. It is added **only** when the build enables server mode
 * (`ENABLE_SERVER_MODE=true`, see app.config.js); a build without the feature keeps
 * the manifest unchanged.
 *
 * Options: `{ enabled: boolean }`.
 */
module.exports = function withServerModeCleartext(config, { enabled = false } = {}) {
  if (!enabled) return config;
  return withAndroidManifest(config, (config) => {
    const application = config.modResults.manifest.application?.[0];
    if (application) {
      application.$['android:usesCleartextTraffic'] = 'true';
    }
    return config;
  });
};
