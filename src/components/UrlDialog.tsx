import { useState, type FormEvent } from 'react';

import { Modal } from './Modal';

interface Props {
  busy: boolean;
  onSubmit: (url: string) => void;
  onClose: () => void;
}

export function UrlDialog({ busy, onSubmit, onClose }: Props) {
  const [url, setUrl] = useState('');
  const valid = /^https?:\/\/\S+$/i.test(url.trim());

  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (valid && !busy) onSubmit(url.trim());
  };

  return (
    <Modal
      title="Use image URL"
      onClose={onClose}
      footer={
        <>
          <button className="button" onClick={onClose}>
            Cancel
          </button>
          <button className="button primary" type="submit" form="url-form" disabled={!valid || busy}>
            {busy ? 'Checking…' : 'OK'}
          </button>
        </>
      }
    >
      <form id="url-form" onSubmit={submit}>
        <input
          className="text-input"
          type="url"
          autoFocus
          spellCheck={false}
          placeholder="https://example.com/os.img.xz"
          value={url}
          onChange={(e) => setUrl(e.target.value)}
        />
        <p className="muted small">The image is streamed straight to the drive; nothing is saved to disk.</p>
      </form>
    </Modal>
  );
}
