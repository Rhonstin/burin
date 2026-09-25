// Typed bridge to the Rust side. Shapes mirror burin-core's serde types.
import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';

export interface Mountpoint {
  path: string;
  label: string | null;
}

export interface Drive {
  device: string;
  raw: string;
  description: string;
  size: number | null;
  logicalBlockSize: number;
  physicalBlockSize: number;
  busType: string | null;
  partitionTableType: string | null;
  isReadOnly: boolean;
  isSystem: boolean;
  isRemovable: boolean;
  isUsb: boolean;
  isCard: boolean;
  isVirtual: boolean;
  mountpoints: Mountpoint[];
}

export type Compression = 'none' | 'gzip' | 'xz' | 'bzip2' | 'zstd' | 'zip';

export type SourceKind = 'file' | 'url';

export interface SourceInfo {
  kind: SourceKind;
  /** File path or URL. */
  path: string;
  name: string;
  compressedSize: number | null;
  size: number | null;
  isSizeEstimated: boolean;
  compression: Compression;
  entryName: string | null;
}

export type Stage = 'flashing' | 'verifying';

export interface Progress {
  stage: Stage;
  position: number;
  total: number | null;
  percentage: number | null;
  speed: number;
  eta: number | null;
  active: number;
  failed: number;
}

export interface DeviceFailure {
  device: string;
  error: string;
}

export interface FlashResult {
  bytesWritten: number;
  successful: string[];
  failed: DeviceFailure[];
  cancelled: boolean;
  checksum: string | null;
  durationSecs: number;
}

export interface FlashFinished {
  status: 'success' | 'partial' | 'failed' | 'cancelled' | 'error';
  result: FlashResult | null;
  error: string | null;
}

export interface FlashRequest {
  image: string;
  kind: SourceKind;
  devices: string[];
  verify: boolean;
  eject: boolean;
  allowSystem: boolean;
}

export const api = {
  listDrives: () => invoke<Drive[]>('list_drives'),
  inspectImage: (path: string) => invoke<SourceInfo>('inspect_image', { path }),
  inspectUrl: (url: string) => invoke<SourceInfo>('inspect_url', { url }),
  supportedExtensions: () => invoke<string[]>('supported_extensions'),
  startFlash: (request: FlashRequest) => invoke<void>('start_flash', { request }),
  cancelFlash: () => invoke<void>('cancel_flash'),
};

function on<T>(event: string, handler: (payload: T) => void): Promise<UnlistenFn> {
  return listen<T>(event, (e) => handler(e.payload));
}

export const events = {
  drivesChanged: (h: (drives: Drive[]) => void) => on('drives-changed', h),
  progress: (h: (p: Progress) => void) => on('flash-progress', h),
  fail: (h: (f: DeviceFailure) => void) => on('flash-fail', h),
  finished: (h: (f: FlashFinished) => void) => on('flash-finished', h),
};
