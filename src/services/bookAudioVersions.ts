import type { BookAudioVersions } from '../../modules/expo-rust-bridge';

export interface AudioVersion {
  label: string;
  /** Preserve the identifiers for encodings the catalogue lists separately. */
  codes: string;
  spatial: boolean;
}

/** Omit names already shown in the label, including "format4" / "Format 4". */
function formatCodes(label: string, ...values: (string | null)[]): string {
  const normalize = (value: string) => value.replace(/\s/g, '').toLowerCase();
  const seen = new Set([normalize(label)]);
  const codes: string[] = [];
  for (const value of values) {
    const code = value?.trim();
    if (!code || seen.has(normalize(code))) continue;
    seen.add(normalize(code));
    codes.push(code);
  }
  return codes.join(' · ');
}

/** Only derive rates and channels from an explicit encoding, never from a file extension. */
function codecLabel(name: string | null, codec: string | null, format: string | null): string {
  const match = /^LC_(\d+)_(\d+)_(mono|stereo)$/i.exec(codec?.trim() ?? '');
  if (match) {
    const [, bitrate, rate, channels] = match;
    const kind = channels.toLowerCase() === 'mono' ? 'Mono' : 'Stereo';
    return `${kind} · ${bitrate} kbps · ${Number(rate) / 1000} kHz`;
  }

  const id = name?.trim() || codec?.trim() || format?.trim() || '';
  if (/^aax$/i.test(id)) return 'AAX';
  if (/^format4$/i.test(id)) return 'Format 4';
  return id;
}

/** One row per distinct version. Audible reports spatial assets outside available_codecs. */
export function audioVersions(data: BookAudioVersions): AudioVersion[] {
  const rows = new Map<string, AudioVersion>();
  const add = (label: string, spatial: boolean, ...ids: (string | null)[]) => {
    if (!label) return;
    const codes = formatCodes(label, ...ids);
    const key = `${label}|${codes}`.toLowerCase();
    rows.set(key, { label, codes, spatial });
  };

  for (const asset of data.audio_assets ?? []) {
    if (asset.is_spatial) {
      const name = /^dolby$/i.test(asset.name ?? '') ? 'Dolby Atmos' : formatCodes('Spatial Audio', asset.name);
      add(name ? `Spatial Audio · ${name}` : 'Spatial Audio', true, asset.codec, asset.format);
    } else {
      add(codecLabel(asset.name, asset.codec, asset.format), false, asset.name, asset.codec, asset.format);
    }
  }

  // Libraries synced before the version list was stored still know about spatial audio.
  if (data.is_spatial && !Array.from(rows.values()).some(row => row.spatial)) {
    add('Spatial Audio', true);
  }
  for (const codec of data.available_codecs ?? []) {
    const { name, enhanced_codec, format } = codec;
    add(codecLabel(name, enhanced_codec, format), false, name, enhanced_codec, format);
  }
  return Array.from(rows.values());
}
