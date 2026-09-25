import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { getCurrentWebview } from '@tauri-apps/api/webview';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { ask, open } from '@tauri-apps/plugin-dialog';

import {
  api,
  events,
  type DeviceFailure,
  type Drive,
  type FlashFinished,
  type Progress,
  type SourceInfo,
  type SourceKind,
} from './api';
import { driveStatuses, isSelectable } from './constraints';
import { bytes, middleEllipsis } from './format';
import { DriveSelector } from './components/DriveSelector';
import { Finish } from './components/Finish';
import { DriveIcon, FlashIcon, GearIcon, ImageIcon } from './components/icons';
import { Modal } from './components/Modal';
import { ProgressPanel } from './components/ProgressPanel';
import { UrlDialog } from './components/UrlDialog';
import { loadSettings, saveSettings, type Settings } from './settings';

type Phase = 'select' | 'flashing' | 'done';

const hostOf = (url: string) => {
  try {
    return new URL(url).host;
  } catch {
    return url;
  }
};

export default function App() {
  const [drives, setDrives] = useState<Drive[]>([]);
  const [image, setImage] = useState<SourceInfo | null>(null);
  const [loadingImage, setLoadingImage] = useState(false);
  const [selected, setSelected] = useState<string[]>([]);
  const [phase, setPhase] = useState<Phase>('select');
  const [progress, setProgress] = useState<Progress | null>(null);
  const [cancelling, setCancelling] = useState(false);
  const [finished, setFinished] = useState<FlashFinished | null>(null);
  const [failures, setFailures] = useState<DeviceFailure[]>([]);
  const [settings, setSettings] = useState<Settings>(loadSettings);
  const [extensions, setExtensions] = useState<string[]>([]);

  const [selectorOpen, setSelectorOpen] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [urlOpen, setUrlOpen] = useState(false);
  const [warning, setWarning] = useState<Drive[] | null>(null);
  const [error, setError] = useState<{ title: string; message: string } | null>(null);

  const phaseRef = useRef(phase);
  phaseRef.current = phase;

  // Drives: initial scan plus hotplug updates from the Rust watcher.
  useEffect(() => {
    api.listDrives().then(setDrives).catch((e) => console.error('list_drives', e));
    api.supportedExtensions().then(setExtensions);
    const subs = [
      events.drivesChanged(setDrives),
      events.progress((p) => setProgress(p)),
      events.fail((f) => setFailures((list) => [...list, f])),
      events.finished((f) => {
        setCancelling(false);
        if (f.status === 'cancelled') {
          setPhase('select');
        } else if (f.status === 'error') {
          setPhase('select');
          setError({ title: 'Flash failed', message: f.error ?? 'Unknown error' });
        } else {
          setFinished(f);
          setPhase('done');
        }
      }),
    ];
    return () => subs.forEach((s) => s.then((unlisten) => unlisten()));
  }, []);

  // Forget selected drives that were unplugged (not mid-flash: the result screen names them).
  useEffect(() => {
    if (phase !== 'select') return;
    setSelected((sel) => sel.filter((d) => drives.some((x) => x.device === d && isSelectable(x, image))));
  }, [drives, image, phase]);

  // Closing mid-flash would leave the drive half-written: ask first.
  useEffect(() => {
    const unlisten = getCurrentWindow().onCloseRequested(async (event) => {
      if (phaseRef.current !== 'flashing') return;
      const leave = await ask('You are currently flashing a drive. Closing may leave it in an unusable state.', {
        title: 'Flash in progress',
        kind: 'warning',
        okLabel: 'Yes, quit',
        cancelLabel: 'Cancel',
      });
      if (!leave) event.preventDefault();
    });
    return () => void unlisten.then((u) => u());
  }, []);

  const selectImage = useCallback(
    async (path: string, kind: SourceKind = 'file') => {
      setLoadingImage(true);
      try {
        const info = kind === 'url' ? await api.inspectUrl(path) : await api.inspectImage(path);
        setImage(info);
        setUrlOpen(false);
        // Like Etcher: auto-pick the only sensible target.
        setSelected((sel) => {
          if (sel.length) return sel;
          const candidates = drives.filter((d) => isSelectable(d, info) && driveStatuses(d, info).length === 0);
          return candidates.length === 1 ? [candidates[0].device] : sel;
        });
      } catch (e) {
        setError({ title: 'Error opening source', message: String(e) });
      } finally {
        setLoadingImage(false);
      }
    },
    [drives],
  );

  // Drag & drop an image anywhere on the window.
  useEffect(() => {
    const unlisten = getCurrentWebview().onDragDropEvent((event) => {
      if (event.payload.type === 'drop' && phaseRef.current === 'select' && event.payload.paths[0]) {
        selectImage(event.payload.paths[0]);
      }
    });
    return () => void unlisten.then((u) => u());
  }, [selectImage]);

  const pickFile = async () => {
    const path = await open({
      multiple: false,
      directory: false,
      filters: [
        { name: 'OS Images', extensions },
        { name: 'All files', extensions: ['*'] },
      ],
    });
    if (typeof path === 'string') selectImage(path);
  };

  const selectedDrives = useMemo(() => drives.filter((d) => selected.includes(d.device)), [drives, selected]);

  const startFlash = async (confirmedSystem: boolean) => {
    if (!image) return;
    setWarning(null);
    setProgress(null);
    setFailures([]);
    setFinished(null);
    setPhase('flashing');
    try {
      await api.startFlash({
        image: image.path,
        kind: image.kind,
        devices: selected,
        verify: settings.verify,
        eject: settings.eject,
        allowSystem: confirmedSystem,
      });
    } catch (e) {
      setPhase('select');
      setError({ title: 'Could not start flashing', message: String(e) });
    }
  };

  const onFlashClick = () => {
    const risky = selectedDrives.filter((d) =>
      driveStatuses(d, image).some((s) => s.kind === 'system' || s.kind === 'large'),
    );
    if (risky.length) setWarning(risky);
    else startFlash(false);
  };

  const cancel = () => {
    setCancelling(true);
    api.cancelFlash();
  };

  const flashAnother = () => {
    setFinished(null);
    setSelected([]);
    setImage(null);
    setPhase('select');
  };

  const updateSettings = (patch: Partial<Settings>) => {
    const next = { ...settings, ...patch };
    setSettings(next);
    saveSettings(next);
  };

  const busy = phase === 'flashing';

  return (
    <div className="app">
      <header className="topbar">
        <div className="brand">
          <FlashIcon size={18} /> Burin
        </div>
        <button className="icon-button" onClick={() => setSettingsOpen(true)} aria-label="Settings" disabled={busy}>
          <GearIcon />
        </button>
      </header>

      {phase === 'done' && finished ? (
        <Finish finished={finished} drives={drives} imageName={image?.name ?? ''} onFlashAnother={flashAnother} />
      ) : (
        <main className="steps">
          <section className={`step ${image ? 'done' : 'active'}`}>
            <div className="step-icon">
              <ImageIcon />
            </div>
            {image ? (
              <div className="step-info">
                <div className="step-title" title={image.path}>
                  {middleEllipsis(image.entryName ?? image.name, 24)}
                </div>
                <div className="step-sub">
                  {image.kind === 'url' && `${hostOf(image.path)} · `}
                  {bytes(image.size ?? image.compressedSize)}
                  {image.isSizeEstimated && ' (est.)'}
                  {image.compression !== 'none' && ` · ${image.compression}`}
                </div>
                {!busy && (
                  <button className="link" onClick={() => setImage(null)}>
                    Remove
                  </button>
                )}
              </div>
            ) : (
              <>
                <button className="button primary" onClick={pickFile} disabled={loadingImage}>
                  {loadingImage && !urlOpen ? 'Opening…' : 'Flash from file'}
                </button>
                <button className="link" onClick={() => setUrlOpen(true)} disabled={loadingImage}>
                  Flash from URL
                </button>
                <div className="step-hint">or drop an image here</div>
              </>
            )}
          </section>

          <div className={`connector ${image ? 'lit' : ''}`} />

          <section className={`step ${!image ? 'disabled' : selected.length ? 'done' : 'active'}`}>
            <div className="step-icon">
              <DriveIcon />
            </div>
            {selectedDrives.length ? (
              <div className="step-info">
                <div className="step-title">
                  {selectedDrives.length === 1
                    ? middleEllipsis(selectedDrives[0].description, 24)
                    : `${selectedDrives.length} targets`}
                </div>
                <div className="step-sub">
                  {selectedDrives.length === 1
                    ? `${bytes(selectedDrives[0].size)} · ${selectedDrives[0].device}`
                    : selectedDrives.map((d) => d.device).join(', ')}
                </div>
                {!busy && (
                  <button className="link" onClick={() => setSelectorOpen(true)}>
                    Change
                  </button>
                )}
              </div>
            ) : (
              <>
                <button className="button primary" disabled={!image} onClick={() => setSelectorOpen(true)}>
                  Select target
                </button>
                <div className="step-hint">
                  {drives.length ? `${drives.length} drive${drives.length === 1 ? '' : 's'} found` : 'Plug a target drive'}
                </div>
              </>
            )}
          </section>

          <div className={`connector ${selected.length ? 'lit' : ''}`} />

          <section className={`step ${image && selected.length ? 'active' : 'disabled'}`}>
            <div className="step-icon">
              <FlashIcon />
            </div>
            {busy ? (
              <ProgressPanel progress={progress} cancelling={cancelling} onCancel={cancel} />
            ) : (
              <>
                <button className="button primary" disabled={!image || !selected.length} onClick={onFlashClick}>
                  Flash!
                </button>
                <div className="step-hint">{settings.verify ? 'with validation' : 'without validation'}</div>
              </>
            )}
            {busy && failures.length > 0 && (
              <div className="error-text small">{failures.map((f) => f.device).join(', ')} failed</div>
            )}
          </section>
        </main>
      )}

      {selectorOpen && (
        <DriveSelector
          drives={drives}
          image={image}
          selected={selected}
          onClose={() => setSelectorOpen(false)}
          onSelect={(devices) => {
            setSelected(devices);
            setSelectorOpen(false);
          }}
        />
      )}

      {warning && (
        <Modal
          title={warning.some((d) => d.isSystem) ? "You are about to erase your computer's drives" : 'You are about to erase an unusually large drive'}
          onClose={() => setWarning(null)}
          footer={
            <>
              <button className="button" onClick={() => setWarning(null)}>
                Change target
              </button>
              <button className="button danger" onClick={() => startFlash(warning.some((d) => d.isSystem))}>
                Yes, I'm sure
              </button>
            </>
          }
        >
          <p>
            {warning.some((d) => d.isSystem)
              ? 'Selecting your system drive is dangerous and will erase your drive!'
              : "Make sure it doesn't contain files that you want to keep."}
          </p>
          <ul className="plain-list">
            {warning.map((d) => (
              <li key={d.device}>
                <strong>{d.description}</strong> <span className="muted">{d.device} · {bytes(d.size)}</span>
              </li>
            ))}
          </ul>
        </Modal>
      )}

      {urlOpen && (
        <UrlDialog busy={loadingImage} onSubmit={(url) => selectImage(url, 'url')} onClose={() => setUrlOpen(false)} />
      )}

      {settingsOpen && (
        <Modal title="Settings" onClose={() => setSettingsOpen(false)}>
          <label className="toggle">
            <input type="checkbox" checked={settings.verify} onChange={(e) => updateSettings({ verify: e.target.checked })} />
            Validate write on success
          </label>
          <label className="toggle">
            <input type="checkbox" checked={settings.eject} onChange={(e) => updateSettings({ eject: e.target.checked })} />
            Eject on success
          </label>
        </Modal>
      )}

      {error && (
        <Modal
          title={error.title}
          onClose={() => setError(null)}
          footer={
            <button className="button primary" onClick={() => setError(null)}>
              OK
            </button>
          }
        >
          <p className="pre">{error.message}</p>
        </Modal>
      )}
    </div>
  );
}
