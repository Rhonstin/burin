import type { Drive, FlashFinished } from '../api';
import { bytes, duration } from '../format';
import { CheckIcon } from './icons';

interface Props {
  finished: FlashFinished;
  drives: Drive[];
  imageName: string;
  onFlashAnother: () => void;
}

export function Finish({ finished, drives, imageName, onFlashAnother }: Props) {
  const result = finished.result;
  const ok = result?.successful ?? [];
  const failed = result?.failed ?? [];
  const success = failed.length === 0;
  const name = (device: string) => drives.find((d) => d.device === device)?.description ?? device;
  const speed = result && result.durationSecs > 0 ? result.bytesWritten / result.durationSecs : null;

  return (
    <div className="finish">
      <div className={`finish-title ${success ? 'ok' : 'bad'}`}>
        {success && (
          <span className="finish-check">
            <CheckIcon size={22} />
          </span>
        )}
        <h1>{success ? 'Flash Completed!' : ok.length ? 'Flash partially completed' : 'Flash Failed.'}</h1>
      </div>
      <p className="muted">{imageName}</p>

      <div className="finish-stats">
        <div>
          <strong className="ok-text">{ok.length}</strong> successful {ok.length === 1 ? 'target' : 'targets'}
        </div>
        {failed.length > 0 && (
          <div>
            <strong className="error-text">{failed.length}</strong> failed {failed.length === 1 ? 'target' : 'targets'}
          </div>
        )}
        {result && (
          <div className="muted small">
            {bytes(result.bytesWritten)} in {duration(result.durationSecs)}
            {speed != null && ` · ${bytes(speed)}/s`}
          </div>
        )}
        {result?.checksum && <div className="muted small mono">xxh3-128: {result.checksum}</div>}
      </div>

      {failed.length > 0 && (
        <ul className="failure-list">
          {failed.map((f) => (
            <li key={f.device}>
              <strong>{name(f.device)}</strong> <span className="muted">({f.device})</span>
              <div className="error-text small">{f.error}</div>
            </li>
          ))}
        </ul>
      )}

      <button className="button primary" onClick={onFlashAnother}>
        Flash another
      </button>
    </div>
  );
}
