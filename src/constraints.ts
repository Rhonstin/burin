// Port of Etcher's drive-constraints.ts. burin-writer enforces the same
// rules again with root rights; this copy only drives the UI.
import type { Drive, SourceInfo } from './api';

export const LARGE_DRIVE_SIZE = 128e9;

export type StatusKind = 'locked' | 'tooSmall' | 'containsImage' | 'system' | 'large';

export interface Status {
  kind: StatusKind;
  severity: 'error' | 'warning';
  label: string;
}

const STATUSES: Record<StatusKind, Status> = {
  locked: { kind: 'locked', severity: 'error', label: 'Locked' },
  tooSmall: { kind: 'tooSmall', severity: 'error', label: 'Too small' },
  containsImage: { kind: 'containsImage', severity: 'error', label: 'Source drive' },
  system: { kind: 'system', severity: 'warning', label: 'System drive' },
  large: { kind: 'large', severity: 'warning', label: 'Large drive' },
};

export function isDriveLargeEnough(drive: Drive, image: SourceInfo): boolean {
  const size = drive.size ?? 0;
  if (image.isSizeEstimated) return size >= (image.compressedSize ?? 0);
  return size >= (image.size ?? 0);
}

/** Whether `path` lies under the mountpoint `mount` (POSIX or Windows). */
function isInside(path: string, mount: string): boolean {
  const target = path.replace(/\\/g, '/');
  const dir = mount.replace(/\\/g, '/').replace(/\/+$/, '');
  if (dir === '') return target.startsWith('/'); // mounted at "/"
  const windows = /^[A-Za-z]:/.test(dir);
  const [a, b] = windows ? [target.toLowerCase(), dir.toLowerCase()] : [target, dir];
  return a === b || a.startsWith(b + '/');
}

export function isSourceDrive(drive: Drive, image: SourceInfo): boolean {
  return image.kind === 'file' && drive.mountpoints.some((m) => isInside(image.path, m.path));
}

export function driveStatuses(drive: Drive, image: SourceInfo | null): Status[] {
  const list: Status[] = [];
  if (drive.isReadOnly) list.push(STATUSES.locked);
  if (image && drive.size != null && !isDriveLargeEnough(drive, image)) {
    list.push(STATUSES.tooSmall);
    return list;
  }
  if (drive.isSystem) list.push(STATUSES.system);
  else if ((drive.size ?? 0) > LARGE_DRIVE_SIZE) list.push(STATUSES.large);
  if (image && isSourceDrive(drive, image)) list.push(STATUSES.containsImage);
  return list;
}

export const isSelectable = (drive: Drive, image: SourceInfo | null) =>
  !driveStatuses(drive, image).some((s) => s.severity === 'error');

export const hasWarning = (drive: Drive, image: SourceInfo | null) =>
  driveStatuses(drive, image).some((s) => s.severity === 'warning');
