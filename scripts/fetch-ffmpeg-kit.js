/**
 * Puts the pinned FFmpeg-Kit library in build-assets/ffmpeg-kit.aar (git-ignored).
 *
 * It is built in https://github.com/Promises/librisync-ffmpeg; ffmpeg-kit.json pins the
 * version and the checksum. `withFFmpegKit` runs this on every prebuild.
 * `npm run fetch:ffmpeg` runs it by hand and also updates an android/ folder that was
 * generated earlier. FFMPEG_KIT_AAR=/path/to.aar uses a local build instead (F-Droid).
 */
const crypto = require('crypto');
const fs = require('fs');
const path = require('path');

const RELEASES = 'https://github.com/Promises/librisync-ffmpeg/releases/download';

const sha256 = (data) => crypto.createHash('sha256').update(data).digest('hex');

async function ensureFFmpegKit(projectRoot) {
  const target = path.join(projectRoot, 'build-assets', 'ffmpeg-kit.aar');
  fs.mkdirSync(path.dirname(target), { recursive: true });

  if (process.env.FFMPEG_KIT_AAR) {
    fs.copyFileSync(process.env.FFMPEG_KIT_AAR, target);
    return target;
  }

  const pin = JSON.parse(fs.readFileSync(path.join(projectRoot, 'ffmpeg-kit.json'), 'utf8'));
  if (fs.existsSync(target) && sha256(fs.readFileSync(target)) === pin.sha256) return target;

  const url = `${RELEASES}/v${pin.version}/librisync-ffmpeg-${pin.version}.aar`;
  const response = await fetch(url);
  if (!response.ok) throw new Error(`Downloading ${url} failed: HTTP ${response.status}`);
  const data = Buffer.from(await response.arrayBuffer());
  const actual = sha256(data);
  if (actual !== pin.sha256) {
    throw new Error(`${url} has SHA-256 ${actual}, but ffmpeg-kit.json pins ${pin.sha256}`);
  }
  fs.writeFileSync(target, data);
  return target;
}

/** Copy the library into the generated Android project, where Gradle reads it. */
function installFFmpegKit(projectRoot, source) {
  const libs = path.join(projectRoot, 'android', 'app', 'libs');
  fs.mkdirSync(libs, { recursive: true });
  const target = path.join(libs, 'ffmpeg-kit.aar');
  fs.copyFileSync(source, target);
  return target;
}

module.exports = { ensureFFmpegKit, installFFmpegKit };

if (require.main === module) {
  const projectRoot = path.join(__dirname, '..');
  ensureFFmpegKit(projectRoot)
    .then((source) =>
      fs.existsSync(path.join(projectRoot, 'android', 'app')) ? installFFmpegKit(projectRoot, source) : source
    )
    .then((file) => console.log(`FFmpeg-Kit ready: ${file}`))
    .catch((error) => {
      console.error(error.message);
      process.exit(1);
    });
}
