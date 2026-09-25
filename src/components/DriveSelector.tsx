import { useState } from 'react';

import type { Drive, SourceInfo } from '../api';
import { driveStatuses, isSelectable } from '../constraints';
import { bytes } from '../format';
import { CheckIcon, DriveIcon } from './icons';
import { Modal } from './Modal';

interface Props {
  drives: Drive[];
  image: SourceInfo | null;
  selected: string[];
  onSelect: (devices: string[]) => void;
  onClose: () => void;
}

export function DriveSelector({ drives, image, selected, onSelect, onClose }: Props) {
  const [picked, setPicked] = useState<string[]>(selected);
  const [showHidden, setShowHidden] = useState(() => drives.some((d) => d.isSystem && selected.includes(d.device)));

  const hidden = drives.filter((d) => d.isSystem);
  const visible = showHidden ? drives : drives.filter((d) => !d.isSystem);

  const toggle = (drive: Drive) =>
    setPicked((p) => (p.includes(drive.device) ? p.filter((x) => x !== drive.device) : [...p, drive.device]));

  return (
    <Modal
      title="Select target"
      wide
      onClose={onClose}
      footer={
        <>
          <span className="muted">
            {picked.length} of {drives.length} selected
          </span>
          <button className="button primary" disabled={picked.length === 0} onClick={() => onSelect(picked)}>
            Select {picked.length > 0 ? `(${picked.length})` : ''}
          </button>
        </>
      }
    >
      {visible.length === 0 && (
        <div className="empty">
          <DriveIcon size={48} />
          <p>Plug a target drive</p>
        </div>
      )}
      <ul className="drive-list">
        {visible.map((drive) => {
          const statuses = driveStatuses(drive, image);
          const enabled = isSelectable(drive, image);
          const checked = picked.includes(drive.device);
          return (
            <li key={drive.device}>
              <button
                className={`drive-row ${checked ? 'checked' : ''}`}
                disabled={!enabled}
                onClick={() => toggle(drive)}
                aria-pressed={checked}
              >
                <span className="checkbox">{checked && <CheckIcon size={14} />}</span>
                <span className="drive-main">
                  <span className="drive-name">{drive.description}</span>
                  <span className="drive-meta">
                    {drive.device}
                    {drive.mountpoints.length > 0 && ` · ${drive.mountpoints.map((m) => m.label ?? m.path).join(', ')}`}
                  </span>
                </span>
                <span className="drive-badges">
                  {statuses.map((s) => (
                    <span key={s.kind} className={`badge ${s.severity}`}>
                      {s.label}
                    </span>
                  ))}
                </span>
                <span className="drive-size">{bytes(drive.size)}</span>
              </button>
            </li>
          );
        })}
      </ul>
      {hidden.length > 0 && (
        <button className="link" onClick={() => setShowHidden((v) => !v)}>
          {showHidden ? 'Hide' : 'Show'} {hidden.length} system {hidden.length === 1 ? 'drive' : 'drives'}
        </button>
      )}
    </Modal>
  );
}
