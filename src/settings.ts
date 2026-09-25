export interface Settings {
  /** Read the drives back after writing. */
  verify: boolean;
  /** Eject (unmount) the drives when done. */
  eject: boolean;
}

const KEY = 'burin.settings';
const DEFAULTS: Settings = { verify: true, eject: true };

export function loadSettings(): Settings {
  try {
    return { ...DEFAULTS, ...JSON.parse(localStorage.getItem(KEY) ?? '{}') };
  } catch {
    return DEFAULTS;
  }
}

export function saveSettings(settings: Settings) {
  try {
    localStorage.setItem(KEY, JSON.stringify(settings));
  } catch {
    // Settings are a convenience; ignore storage failures.
  }
}
