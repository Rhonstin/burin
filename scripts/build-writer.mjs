// Builds burin-writer and places it where Tauri's `externalBin` expects it:
// src-tauri/binaries/burin-writer-<target-triple>[.exe]
import { execFileSync } from 'node:child_process';
import { copyFileSync, mkdirSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');
const release = process.argv.includes('--release');
const targetArg = process.argv.find((a) => a.startsWith('--target='));

// `tauri build --target <triple>` exports TAURI_ENV_TARGET_TRIPLE to this hook.
const explicit = targetArg?.slice('--target='.length) ?? process.env.TAURI_ENV_TARGET_TRIPLE;
const host = execFileSync('rustc', ['--print', 'host-tuple'], { encoding: 'utf8' }).trim();
const triple = explicit ?? host;
const cross = triple !== host;

const args = ['build', '-p', 'burin-writer'];
if (release) args.push('--release');
if (cross) args.push('--target', triple);
execFileSync('cargo', args, { cwd: root, stdio: 'inherit' });

const ext = triple.includes('windows') ? '.exe' : '';
const profile = release ? 'release' : 'debug';
const built = join(root, 'target', ...(cross ? [triple] : []), profile, `burin-writer${ext}`);
const dest = join(root, 'src-tauri', 'binaries', `burin-writer-${triple}${ext}`);
mkdirSync(dirname(dest), { recursive: true });
copyFileSync(built, dest);
console.log(`burin-writer -> ${dest}`);
