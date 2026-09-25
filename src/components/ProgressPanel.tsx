import type { Progress } from '../api';
import { bytes, duration } from '../format';

interface Props {
  progress: Progress | null;
  cancelling: boolean;
  onCancel: () => void;
}

export function ProgressPanel({ progress, cancelling, onCancel }: Props) {
  const pct = progress?.percentage ?? null;
  const verifying = progress?.stage === 'verifying';
  let label: string;
  if (cancelling) label = 'Cancelling…';
  else if (!progress) label = 'Starting…';
  else if (pct != null && pct >= 100) label = 'Finishing…';
  else label = `${pct != null ? `${Math.floor(pct)}% ` : ''}${verifying ? 'Validating…' : 'Flashing…'}`;

  return (
    <div className="progress-panel">
      <div className={`progress-button ${verifying ? 'verifying' : ''}`}>
        <div className="progress-fill" style={{ width: `${pct ?? 0}%` }} />
        <span className="progress-label">{label}</span>
      </div>
      <div className="progress-meta">
        {progress ? (
          <>
            <span>{bytes(progress.speed)}/s</span>
            {progress.eta != null && <span>ETA: {duration(progress.eta)}</span>}
            {progress.failed > 0 && <span className="error-text">{progress.failed} failed</span>}
          </>
        ) : (
          <span>Waiting for authorization…</span>
        )}
      </div>
      <button className="link" onClick={onCancel} disabled={cancelling}>
        {verifying ? 'Skip validation & cancel' : 'Cancel'}
      </button>
    </div>
  );
}
