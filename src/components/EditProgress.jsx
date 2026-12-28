import ProgressBar from './ui/ProgressBar'
import styles from './EditProgress.module.css'

const PHASE_LABELS = {
  download: 'Downloading',
  encode: 'Processing',
  upload: 'Uploading',
}

/**
 * Progress strip for a running server-side edit. `progress` is the latest
 * `edit:progress` payload ({ phase, fraction }) or null before any arrives;
 * without a fraction the bar is indeterminate and only the step label shows.
 */
export default function EditProgress({ progress, onCancel }) {
  const fraction = typeof progress?.fraction === 'number' ? progress.fraction : null
  const label = PHASE_LABELS[progress?.phase] ?? 'Working on the server'

  return (
    <div className={styles.strip} data-testid="edit-progress">
      <span className={styles.label}>
        {label}{fraction !== null ? ` · ${Math.round(fraction * 100)}%` : '…'}
      </span>
      {fraction !== null
        ? <ProgressBar percent={fraction * 100} status="TRANSFERRING" />
        : <div className={styles.indeterminate} aria-hidden="true"><div className={styles.indeterminateFill} /></div>}
      <button type="button" className={styles.cancel} onClick={onCancel}>
        Cancel edit
      </button>
    </div>
  )
}
