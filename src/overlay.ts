import type { OverlayApi } from './global'

// The same window.overlay Electron's preload gave the page, over Tauri. Every call is one command with a channel name;
// Rust checks which window is asking and which channels it may use. Keep in sync with src/global.d.ts.
interface TauriGlobal {
  core: { invoke: (cmd: string, args?: unknown) => Promise<unknown> }
  event: { listen: (name: string, cb: (e: { payload: unknown }) => void, options: { target: { kind: string; label: string } }) => Promise<() => void> }
  webviewWindow: { getCurrentWebviewWindow: () => { label: string } }
}
// In the Electron build the preload has already set window.overlay, and none of this runs.
const tauri = (window as unknown as { __TAURI__?: TauriGlobal }).__TAURI__
const invoke: TauriGlobal['core']['invoke'] = (cmd, args) => tauri!.core.invoke(cmd, args)

// Rust answers requests side by side. These change something saved or heard, so each waits for the one before it.
const IN_ORDER = new Set(['notes:set', 'settings:set', 'settings:reset', 'todos:add', 'todos:toggle', 'todos:remove', 'quick:slide', 'quick:set', 'mixer:set', 'rec:stop'])
let last: Promise<unknown> = Promise.resolve()

type Handler = (e: unknown, value: unknown) => void
const handlers = new Map<string, Set<Handler>>()
const ipcRenderer = {
  // any: each method's real type is in OverlayApi, and Rust validates what it is given
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  invoke: (channel: string, ...args: unknown[]): Promise<any> => {
    const call = (): Promise<unknown> => invoke('overlay_call', { channel, args })
    if (!IN_ORDER.has(channel)) return call()
    return (last = last.then(call, call))
  },
  send: (channel: string, ...args: unknown[]): void => {
    const call = channel === 'overlay:set-interactive' ? invoke('overlay_interactive', { on: args[0] === true }) : invoke('overlay_call', { channel, args })
    void call.catch(() => undefined)
  },
  on: (channel: string, cb: Handler): void => {
    let set = handlers.get(channel)
    if (!set) {
      const made = new Set<Handler>()
      handlers.set(channel, (set = made))
      // for this window only: another notch's events are not this one's
      const target = { kind: 'WebviewWindow', label: tauri!.webviewWindow.getCurrentWebviewWindow().label }
      void tauri!.event.listen(channel, (e) => made.forEach((h) => h(e, e.payload)), { target })
    }
    set.add(cb)
  },
  removeListener: (channel: string, cb: Handler): void => void handlers.get(channel)?.delete(cb)
}

// A click-through window gets no mouse events, so Rust reports the pointer and the page sees an ordinary mousemove
// (Electron's forward: true did the same). null: the pointer left the window.
if (tauri) ipcRenderer.on('overlay:pointer', (_e, p) => {
  if (Array.isArray(p)) document.dispatchEvent(new MouseEvent('mousemove', { clientX: Number(p[0]), clientY: Number(p[1]), bubbles: true }))
  else document.documentElement.dispatchEvent(new MouseEvent('mouseleave'))
})

if (tauri) window.overlay = {
  setInteractive: (interactive: boolean): void => {
    ipcRenderer.send('overlay:set-interactive', interactive)
  },
  quickGet: () => ipcRenderer.invoke('quick:get'),
  quickSet: (action: unknown) => ipcRenderer.invoke('quick:set', action),
  quickPeek: () => ipcRenderer.invoke('quick:peek'),
  quickSlide: (kind: string, value: number) => ipcRenderer.invoke('quick:slide', kind, value),
  quickOpen: (key: string) => ipcRenderer.invoke('quick:open', key),
  quickTool: (key: string) => ipcRenderer.invoke('quick:tool', key),
  networkKind: () => ipcRenderer.invoke('network:kind'),
  hardware: () => ipcRenderer.invoke('hardware:get'),
  windowsDnd: () => ipcRenderer.invoke('windows:dnd'),
  noteDismiss: (id: number) => ipcRenderer.invoke('note:dismiss', id),
  noteOpen: (id: number) => ipcRenderer.invoke('note:open', id),
  projectGet: () => ipcRenderer.invoke('project:get'),
  projectSet: (mode: string) => ipcRenderer.invoke('project:set', mode),
  getStats: () => ipcRenderer.invoke('stats:get'),
  shinjiStatus: () => ipcRenderer.invoke('shinji:status'),
  shinjiUsage: () => ipcRenderer.invoke('shinji:usage'),
  shinjiAsk: (text: string) => ipcRenderer.invoke('shinji:ask', text),
  shinjiOpen: () => ipcRenderer.invoke('shinji:open'),
  searchApps: (query: string) => ipcRenderer.invoke('launcher:search', query),
  searchFiles: (query: string) => ipcRenderer.invoke('launcher:files', query),
  allApps: () => ipcRenderer.invoke('launcher:all'),
  recentFiles: () => ipcRenderer.invoke('launcher:recent'),
  revealFile: (id: string) => ipcRenderer.invoke('launcher:reveal', id),
  appIcon: (id: string) => ipcRenderer.invoke('launcher:icon', id),
  launchApp: (id: string) => ipcRenderer.invoke('launcher:launch', id),
  toggleStar: (id: string) => ipcRenderer.invoke('launcher:toggle-star', id),
  listClipboard: (query: string) => ipcRenderer.invoke('clipboard:list', query),
  listTodos: () => ipcRenderer.invoke('todos:list'),
  addTodo: (text: string) => ipcRenderer.invoke('todos:add', text),
  toggleTodo: (id: string) => ipcRenderer.invoke('todos:toggle', id),
  removeTodo: (id: string) => ipcRenderer.invoke('todos:remove', id),
  clearClips: () => ipcRenderer.invoke('clipboard:clear'),
  copyClip: (id: string) => ipcRenderer.invoke('clipboard:copy', id),
  togglePin: (id: string) => ipcRenderer.invoke('clipboard:toggle-pin', id),
  getSettings: () => ipcRenderer.invoke('settings:get'),
  setSettings: (patch: unknown) => ipcRenderer.invoke('settings:set', patch),
  resetSettings: () => ipcRenderer.invoke('settings:reset'),
  pauseHotkey: (on: boolean) => ipcRenderer.invoke('hotkey:pause', on === true),
  quit: () => ipcRenderer.invoke('app:quit'),
  getNotes: () => ipcRenderer.invoke('notes:get'),
  setNotes: (text: string) => ipcRenderer.invoke('notes:set', text),
  runPower: (action: string) => ipcRenderer.invoke('power:run', action),
  mediaGet: () => ipcRenderer.invoke('media:get'),
  mediaCommand: (c: string) => ipcRenderer.invoke('media:command', c),
  volumeNudge: (delta: number) => ipcRenderer.invoke('volume:nudge', delta),
  listBluetooth: () => ipcRenderer.invoke('bt:list'),
  mediaSeek: (seconds: number) => ipcRenderer.invoke('media:seek', seconds),
  outputList: () => ipcRenderer.invoke('output:list'),
  outputSet: (id: string) => ipcRenderer.invoke('output:set', id),
  mixerList: () => ipcRenderer.invoke('mixer:list'),
  mixerIcon: (pid: number) => ipcRenderer.invoke('mixer:icon', pid),
  mixerSet: (pid: number, volume: number) => ipcRenderer.invoke('mixer:set', pid, volume),
  screenshot: () => ipcRenderer.invoke('capture:shot'),
  snip: () => ipcRenderer.invoke('capture:snip'),
  recStart: () => ipcRenderer.invoke('rec:start'),
  recChunk: (data: Uint8Array): void => {
    const write = (): Promise<unknown> => invoke('rec_chunk', data)
    last = last.then(write, write) // rec:stop waits for the last piece
    void last.catch(() => undefined)
  },
  recStop: () => ipcRenderer.invoke('rec:stop'),
  weatherGet: () => ipcRenderer.invoke('weather:get'),
  weatherFind: (city: string) => ipcRenderer.invoke('weather:find', city),
  lyricsGet: (title: string, artist: string, duration: number) => ipcRenderer.invoke('lyrics:get', title, artist, duration),
  accentColor: () => ipcRenderer.invoke('theme:accent'),
  dockLook: () => ipcRenderer.invoke('dock:look'),
  onDockClose: (cb: () => void): (() => void) => {
    const handler = (): void => cb()
    ipcRenderer.on('dock:close', handler)
    return () => ipcRenderer.removeListener('dock:close', handler)
  },
  onDockLook: (cb: (look: unknown) => void): (() => void) => {
    const handler = (_e: unknown, look: unknown): void => cb(look)
    ipcRenderer.on('dock:look', handler)
    return () => ipcRenderer.removeListener('dock:look', handler)
  },
  reportBug: (description: string, how: 'github' | 'copy') => ipcRenderer.invoke('bug:report', description, how),
  openReview: () => ipcRenderer.invoke('review:open'),
  logError: (msg: string): void => ipcRenderer.send('log:error', msg),
  onPrivacy: (cb: (p: unknown) => void): (() => void) => {
    const handler = (_e: unknown, p: unknown): void => cb(p)
    ipcRenderer.on('overlay:privacy', handler)
    return () => ipcRenderer.removeListener('overlay:privacy', handler)
  },
  onWindows: (cb: (w: unknown) => void): (() => void) => {
    const handler = (_e: unknown, w: unknown): void => cb(w)
    ipcRenderer.on('overlay:windows', handler)
    return () => ipcRenderer.removeListener('overlay:windows', handler)
  },
  whenPresent: () => ipcRenderer.invoke('presence:wait'),
  micGet: () => ipcRenderer.invoke('mic:get'),
  micSet: (muted: boolean) => ipcRenderer.invoke('mic:set', muted),
  showDesktop: () => ipcRenderer.invoke('desktop:toggle'),
  startMenu: () => ipcRenderer.invoke('shell:start'),
  taskView: () => ipcRenderer.invoke('shell:taskview'),
  windowsGet: () => ipcRenderer.invoke('windows:get'),
  onTray: (cb: (t: unknown) => void): (() => void) => {
    const handler = (_e: unknown, t: unknown): void => cb(t)
    ipcRenderer.on('overlay:tray', handler)
    return () => ipcRenderer.removeListener('overlay:tray', handler)
  },
  trayGet: () => ipcRenderer.invoke('tray:get'),
  trayClick: (id: string, button: 'l' | 'r') => ipcRenderer.invoke('tray:click', id, button),
  windowsClick: (id: string) => ipcRenderer.invoke('windows:click', id),
  windowsThumbs: (key: string) => ipcRenderer.invoke('windows:thumbs', key),
  windowsFocus: (id: string) => ipcRenderer.invoke('windows:focus', id),
  windowsPinOrder: (keys: string[]) => ipcRenderer.invoke('windows:pinorder', keys),
  windowsClose: (id: string) => ipcRenderer.invoke('windows:close', id),
  windowsLaunch: (key: string) => ipcRenderer.invoke('windows:launch', key),
  windowsMenu: (key: string) => ipcRenderer.invoke('windows:menu', key),
  onDownload: (cb: (d: unknown) => void): (() => void) => {
    const handler = (_e: unknown, d: unknown): void => cb(d)
    ipcRenderer.on('overlay:download', handler)
    return () => ipcRenderer.removeListener('overlay:download', handler)
  },
  onDownloadDone: (cb: (name: unknown) => void): (() => void) => {
    const handler = (_e: unknown, n: unknown): void => cb(n)
    ipcRenderer.on('overlay:download-done', handler)
    return () => ipcRenderer.removeListener('overlay:download-done', handler)
  },
  listWifi: () => ipcRenderer.invoke('wifi:list'),
  connectWifi: (ssid: string) => ipcRenderer.invoke('wifi:connect', ssid),
  disconnectWifi: () => ipcRenderer.invoke('wifi:disconnect'),
  calendarGet: (force: boolean) => ipcRenderer.invoke('calendar:get', force),
  calendarSet: (url: string) => ipcRenderer.invoke('calendar:set', url),
  updateGet: (check: boolean) => ipcRenderer.invoke('update:get', check),
  updateInstall: () => ipcRenderer.invoke('update:install'),
  // Subscribe to an update's install steps (download progress, checking, installing, failed).
  onUpdateProgress: (cb: (p: unknown) => void): (() => void) => {
    const handler = (_e: unknown, p: unknown): void => cb(p)
    ipcRenderer.on('overlay:update-progress', handler)
    return () => ipcRenderer.removeListener('overlay:update-progress', handler)
  },
  onMedia: (cb: (m: unknown) => void): (() => void) => {
    const handler = (_e: unknown, m: unknown): void => cb(m)
    ipcRenderer.on('overlay:media', handler)
    return () => ipcRenderer.removeListener('overlay:media', handler)
  },
  onNote: (cb: (n: unknown) => void): (() => void) => {
    const handler = (_e: unknown, n: unknown): void => cb(n)
    ipcRenderer.on('overlay:note', handler)
    return () => ipcRenderer.removeListener('overlay:note', handler)
  },
  onUpdate: (cb: (u: unknown) => void): (() => void) => {
    const handler = (_e: unknown, u: unknown): void => cb(u)
    ipcRenderer.on('overlay:update', handler)
    return () => ipcRenderer.removeListener('overlay:update', handler)
  },
  // Subscribe to full-screen changes on the notch's display. Returns an unsubscribe function.
  onFullscreen: (cb: (fullscreen: boolean) => void): (() => void) => {
    const handler = (_e: unknown, fs: unknown): void => cb(fs === true)
    ipcRenderer.on('overlay:fullscreen', handler)
    return () => ipcRenderer.removeListener('overlay:fullscreen', handler)
  },
  // Subscribe to a window coming under (or leaving) the notch, for Smart hide.
  onCovered: (cb: (covered: boolean) => void): (() => void) => {
    const handler = (_e: unknown, c: unknown): void => cb(c === true)
    ipcRenderer.on('overlay:covered', handler)
    return () => ipcRenderer.removeListener('overlay:covered', handler)
  },
  // Subscribe to the Start menu opening or closing (only while Gabay stands in for the taskbar).
  onStart: (cb: (open: boolean) => void): (() => void) => {
    const handler = (_e: unknown, open: unknown): void => cb(open === true)
    ipcRenderer.on('overlay:start', handler)
    return () => ipcRenderer.removeListener('overlay:start', handler)
  },
  // Subscribe to the PC locking (true) or unlocking (false).
  onLock: (cb: (locked: boolean) => void): (() => void) => {
    const handler = (_e: unknown, locked: unknown): void => cb(locked === true)
    ipcRenderer.on('overlay:lock', handler)
    return () => ipcRenderer.removeListener('overlay:lock', handler)
  },
  // Subscribe to the global-hotkey summon. Returns an unsubscribe function.
  onSummon: (cb: () => void): (() => void) => {
    const handler = (): void => cb()
    ipcRenderer.on('overlay:summon', handler)
    return () => ipcRenderer.removeListener('overlay:summon', handler)
  },
  onDismiss: (cb: () => void): (() => void) => {
    const handler = (): void => cb()
    ipcRenderer.on('overlay:dismiss', handler)
    return () => ipcRenderer.removeListener('overlay:dismiss', handler)
  }
} as OverlayApi
