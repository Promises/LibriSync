import type { WantedBy } from '../api/types';
import styles from './WantedBy.module.css';

/** "→ Pixel 6": paired devices that will pull this book once the server has it. */
export function WantedByChips({ devices, compact = false }: { devices: WantedBy[]; compact?: boolean }) {
  if (devices.length === 0) return null;
  return (
    <ul className={compact ? `${styles.list} ${styles.compact}` : styles.list} aria-label="Wanted on devices">
      {devices.map((d) => (
        <li key={d.deviceId} className={styles.chip} title={`${d.name} will download this book from the server`}>
          <span aria-hidden>→</span> {d.name}
        </li>
      ))}
    </ul>
  );
}
