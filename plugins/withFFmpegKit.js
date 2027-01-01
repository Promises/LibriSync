const { withAppBuildGradle, withDangerousMod } = require('@expo/config-plugins');
const { ensureFFmpegKit, installFFmpegKit } = require('../scripts/fetch-ffmpeg-kit');

/**
 * Expo config plugin to integrate FFmpeg-Kit with 16KB page alignment
 *
 * This plugin:
 * 1. Downloads the version pinned in ffmpeg-kit.json (see scripts/fetch-ffmpeg-kit.js)
 *    and copies it to android/app/libs/. A missing or altered library fails the prebuild.
 * 2. Adds gradle dependencies for FFmpeg-Kit
 */
const withFFmpegKit = (config) => {
  // Step 1: Add gradle dependencies
  config = withAppBuildGradle(config, (config) => {
    const buildGradle = config.modResults.contents;

    // Check if FFmpeg-Kit dependencies are already added
    if (buildGradle.includes('ffmpeg-kit.aar') || buildGradle.includes('smart-exception-java')) {
      console.log('FFmpeg-Kit dependencies already present in build.gradle');
      return config;
    }

    // Find the dependencies block and add FFmpeg-Kit
    const dependenciesBlockRegex = /dependencies\s*\{[\s\S]*?\n\}/;
    const match = buildGradle.match(dependenciesBlockRegex);

    if (!match) {
      console.error('Could not find dependencies block in build.gradle');
      return config;
    }

    const dependenciesBlock = match[0];

    // Add FFmpeg-Kit dependencies before the closing brace
    const updatedDependenciesBlock = dependenciesBlock.replace(
      /(\n\})/,
      `\n\n    // FFmpeg-Kit for audio conversion (16KB page aligned)
    implementation fileTree(dir: 'libs', include: ['*.aar'])
    implementation 'com.arthenica:smart-exception-java:0.1.1'$1`
    );

    config.modResults.contents = buildGradle.replace(
      dependenciesBlockRegex,
      updatedDependenciesBlock
    );

    console.log('✓ Added FFmpeg-Kit gradle dependencies');
    return config;
  });

  // Step 2: Put the pinned library in android/app/libs/
  config = withDangerousMod(config, [
    'android',
    async (config) => {
      const projectRoot = config.modRequest.projectRoot;
      installFFmpegKit(projectRoot, await ensureFFmpegKit(projectRoot));
      console.log('✓ Installed FFmpeg-Kit in android/app/libs/');
      return config;
    },
  ]);

  return config;
};

module.exports = withFFmpegKit;
