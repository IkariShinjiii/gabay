// Every channel, event and helper command the page or the old code uses must exist on the Rust side, and nothing extra.
// Run: node scripts/check-rust-parity.mjs
import { readFileSync, readdirSync } from 'node:fs'
import { join } from 'node:path'
import assert from 'node:assert/strict'

const root = new URL('..', import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, '$1')
const read = (...p) => readFileSync(join(root, ...p), 'utf8')
const rustFiles = (dir) =>
  readdirSync(join(root, dir), { recursive: true, encoding: 'utf8' })
    .filter((f) => f.endsWith('.rs'))
    .map((f) => read(dir, f))
    .join('\n')
const all = (text, re) => new Set([...text.matchAll(re)].map((m) => m[1]))
const missing = (want, have) => [...want].filter((x) => !have.has(x))

const shim = read('src/overlay.ts')
const ipc = read('rust/app/src/ipc.rs')
const app = rustFiles('rust/app/src')

const methods = all(read('src/global.d.ts').split('export interface OverlayApi {')[1].split('\n}')[0], /^ {2}(\w+)\(/gm)
const shimMethods = all(shim, /^ {2}(\w+):/gm)
assert.deepEqual(missing(methods, shimMethods), [], 'methods missing from src/overlay.ts')

const channels = all(shim, /ipcRenderer\.(?:invoke|send)\('([^']+)'/g)
channels.delete('overlay:set-interactive') // its own command, so calls stay in order
const arms = new Set([...ipc.split('fn handle(')[1].split('\nfn ')[0].matchAll(/^ {8}((?:"[^"]+"(?: \| )?)+)[^\n]*=>/gm)].flatMap((m) => [...m[1].matchAll(/"([^"]+)"/g)].map((x) => x[1])))
assert.deepEqual(missing(channels, arms), [], 'channels with no Rust handler')
assert.deepEqual(missing(arms, channels), [], 'Rust handlers no page uses')

const events = all(shim, /ipcRenderer\.on\('([^']+)'/g)
const sent = all(app, /"((?:overlay|dock):[a-z-]+)"/g)
assert.deepEqual(missing(events, sent), [], 'events the page waits for that Rust never sends')

// The page-side dock channels must be the ones main.ts guarded with fromDock.
const main = read('electron/main.ts')
const dockOld = new Set([...main.matchAll(/ipcMain\.handle\('([^']+)', (?:async )?\(e[^\n]*\n\s*fromDock\(e\)/g)].map((m) => m[1]))
const dockNew = all(ipc.split('const DOCK')[1].split('];')[0], /"([^"]+)"/g)
dockNew.delete('log:error') // checked by sender in main.ts, not with fromDock
assert.deepEqual([...dockNew].sort(), [...dockOld].sort(), 'channels a dock notch may use')

const native = read('electron/nativeSource.ts').split('static string Run(')[1].split('\n  }\n')[0]
const commands = all(native, /case "(\w+)":/g)
const crates = ['audio', 'media', 'winlist', 'band', 'traybar', 'files'].map((c) => rustFiles(`rust/crates/${c}/src`)).join('\n')
assert.deepEqual(missing(commands, all(crates, /"(\w+)"/g)), [], 'helper commands not ported')
const asked = all(app, /(?:helper::)?(?:call|yes)\("(\w+)"/g)
assert.deepEqual(missing(asked, commands), [], 'the app asks for commands the helper never had')

console.log(`parity ok: ${methods.size} page methods, ${channels.size} channels, ${events.size} events, ${commands.size} helper commands`)
