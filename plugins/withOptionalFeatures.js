const { withAndroidManifest } = require('expo/config-plugins');

/**
 * Expo config plugin: declare hardware features as *optional*
 * (`<uses-feature android:required="false">`).
 *
 * Google Play infers required hardware from the manifest, hides the app from devices
 * without it and, since 2026-11, refuses to send a release for review over it
 * ("Required hardware feature declarations are restricting your app's availability").
 * Declaring the feature explicitly with `required="false"` overrides the inference.
 *
 * - `android.hardware.screen.portrait` — inferred from `orientation: "portrait"`
 *   (`android:screenOrientation="portrait"`). Phones stay locked to portrait; devices
 *   that can't do portrait (some Chromebooks, desktops, XR) run the app letterboxed
 *   instead of being unable to install it.
 * - `android.hardware.camera` and `android.hardware.camera.autofocus` — inferred from
 *   the CAMERA permission that the QR scanner adds for connected mode. The camera only
 *   scans the server's pairing QR code, which can also be typed in, so a device without
 *   a (rear) camera must still get the app. `android.hardware.camera.any` is declared
 *   optional too, so a front-camera-only device isn't excluded either.
 *
 * Options: `{ features: string[] }`, the feature names to declare optional.
 */
module.exports = function withOptionalFeatures(config, { features = [] } = {}) {
  return withAndroidManifest(config, (config) => {
    const manifest = config.modResults.manifest;
    const declared = (manifest['uses-feature'] = manifest['uses-feature'] || []);
    for (const name of features) {
      const existing = declared.find((f) => f.$['android:name'] === name);
      if (existing) {
        existing.$['android:required'] = 'false';
      } else {
        declared.push({ $: { 'android:name': name, 'android:required': 'false' } });
      }
    }
    return config;
  });
};
