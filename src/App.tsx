import { lazy, Suspense, useCallback, useEffect, useRef, useState } from 'react'
import { AnimatePresence, motion } from 'motion/react'
import { COLLAPSE_DELAY_MS, HIDE_DELAY_MS, NOTCH, REVEAL_DWELL_MS, SHINJI_PILL_POLL_MS } from './constants'
import type { ClipCopyResult, DownloadState, LauncherItem, DockApp, TrayIcon, LiveMedia, PowerAction, Settings, SettingsKey, ShinjiResult, UpdateProgress, Weather } from './global'
import Dock from './Dock'
import { parseCommand, type CommandActions } from './commands'
import Launcher, { findSettings, pinnedCount, PIN_COLS } from './Launcher'
import { findEmoji } from './emoji'
import Icon from './Icon'
import NotchStatus, { type NetKind } from './NotchStatus'
import { hexState } from './shinjiState'
import { useBattery } from './useBattery'
import InboxPanel, { type InboxItem } from './InboxPanel'
import NotchToast, { type Toast } from './NotchToast'
import { chime, leftOf, useTimers } from './useTimers'
import { useRecorder } from './useRecorder'
import { applyAccent, resolveAccent } from './accent'
import { ICONS, type IconName } from './icons'
import Welcome from './Welcome'
import UpdateTour, { tourBetween } from './UpdateTour'
import { notesFor } from './whatsNew'
import { useFocusTimer } from './useFocusTimer'
import { tr, setLanguage, type Language } from './i18n'
import Skeleton, { TAB_SKELETON } from './Skeleton'
import TodayPanel from './TodayPanel'

// The big tab panels load the first time they open (the first tab and the launcher are in the main bundle), with a
// skeleton in their place meanwhile.
const ClipboardPanel = lazy(() => import('./ClipboardPanel'))
const NotesPanel = lazy(() => import('./NotesPanel'))
const PowerPanel = lazy(() => import('./PowerPanel'))
const SettingsPanel = lazy(() => import('./SettingsPanel'))
const StatsPanel = lazy(() => import('./StatsPanel'))
const ShinjiPanel = lazy(() => import('./ShinjiPanel'))
const QuickPanel = lazy(() => import('./QuickPanel'))

// The tab bar, most used first; Launch and Settings show as icons (their name is the tooltip and screen reader label).
// Shinji is a companion for the separate Shinji OS app; it is on the bar only while its setting is on.
const BAR_TABS = ['Today', 'Controls', 'Inbox', 'Notes', 'System', 'Launch', 'Settings', 'Shinji'] as const
// Clipboard and Power open from buttons in Controls; while one is open, Controls stays marked in the bar.
const TABS = [...BAR_TABS, 'Clipboard', 'Power'] as const
type Tab = (typeof TABS)[number]
const TAB_ICONS: Partial<Record<Tab, IconName>> = { Launch: 'search', Settings: 'sliders-horizontal' } // not a gear: Controls' gear opens Windows Settings
const barTab = (t: Tab): Tab => (t === 'Clipboard' || t === 'Power' ? 'Controls' : t)

// Preview-only sample icons: a Gabay glyph on a coloured tile (no real app's branding), as an SVG data URL.
const sampleIcon = (name: IconName, from: string, to: string, round = false): string => {
  const shapes = (ICONS[name] as readonly (readonly [string, Record<string, string>])[])
    .map(([tag, attrs]) => `<${tag} ${Object.entries(attrs).map(([k, v]) => `${k}="${v}"`).join(' ')}/>`)
    .join('')
  const svg =
    `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 48 48"><defs><linearGradient id="g" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="${from}"/><stop offset="1" stop-color="${to}"/></linearGradient></defs>` +
    `<rect width="48" height="48" rx="${round ? 24 : 12}" fill="url(#g)"/>` +
    `<g transform="translate(12 12)" fill="none" stroke="#fff" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">${shapes}</g></svg>`
  return `data:image/svg+xml,${encodeURIComponent(svg)}`
}
export const SAMPLE_TRAY: TrayIcon[] = [
  { id: '1-1', tip: 'Chat', icon: sampleIcon('message-square', '#7c86ff', '#4f5bd5', true) },
  { id: '2-1', tip: 'Cloud', icon: sampleIcon('cloud', '#5ab0ff', '#2f7bd6', true) },
  { id: '3-1', tip: 'Music', icon: sampleIcon('music', '#3ddc84', '#1a9e55', true) },
  { id: '4-1', tip: 'Downloads', icon: sampleIcon('download', '#ffb547', '#e07b12', true) },
  { id: '5-1', tip: 'Bluetooth', icon: sampleIcon('bluetooth', '#6aa8ff', '#3567c9', true) },
  { id: '6-1', tip: 'Camera', icon: sampleIcon('camera', '#ff7a7a', '#d64545', true) }
]

export const SAMPLE_WINS: DockApp[] = [
  { key: 'a', name: 'Calendar', icon: sampleIcon('calendar', '#4ea1ff', '#1f6fd1'), pinned: true, wins: [{ id: '1', title: tr('Inbox - Mail'), minimized: false, active: true, attention: false }] },
  { key: 'b', name: 'Browser', icon: sampleIcon('search', '#ff9a5a', '#e0602a'), pinned: true, wins: [
    { id: '2', title: tr('Project notes'), minimized: false, active: false, attention: false },
    { id: '3', title: tr('Recipes'), minimized: true, active: false, attention: false }
  ] },
  { key: 'c', name: 'Notes', icon: sampleIcon('sticky-note', '#ffd35a', '#e0a21f'), pinned: true, wins: [] },
  { key: 'd', name: 'Chat', icon: sampleIcon('message-square', '#a78bfa', '#7c4ddb'), pinned: false, wins: [{ id: '4', title: tr('Chat'), minimized: false, active: false, attention: true }] }
]

const SPRING = { type: 'spring', stiffness: 380, damping: 34 } as const

/** A soft two-note chime for notifications, made on the spot: no sound file, quiet, and short. */
let noteCtx: AudioContext | null = null
function noteChime(): void {
  try {
    noteCtx ??= new AudioContext()
    const ctx = noteCtx
    void ctx.resume()
    const t0 = ctx.currentTime
    ;[880, 1318.5].forEach((f, i) => {
      const o = ctx.createOscillator()
      const g = ctx.createGain()
      const t = t0 + i * 0.11
      o.type = 'sine'
      o.frequency.value = f
      g.gain.setValueAtTime(0, t)
      g.gain.linearRampToValueAtTime(0.12, t + 0.015)
      g.gain.exponentialRampToValueAtTime(0.0001, t + 0.45)
      o.connect(g).connect(ctx.destination)
      o.start(t)
      o.stop(t + 0.5)
    })
  } catch {
    // no audio device: stay silent
  }
}

export default function App(): React.JSX.Element {
  const notchRef = useRef<HTMLDivElement>(null)
  const inputRef = useRef<HTMLInputElement>(null)
  // Dev preview (see electron/main.ts): open straight onto the named tab, with no pointer involved.
  const previewParam = new URLSearchParams(location.hash.slice(1)).get('preview')
  const previewTab = TABS.find((t) => t === previewParam)
  // Dev preview of the first-run tour: open on it with no pointer involved.
  const previewWelcome = previewParam === 'Welcome'
  const previewTour = previewParam === 'Tour'
  // Dev preview of the open-apps row, with made-up apps (never the person's real windows).
  const previewDock = new URLSearchParams(location.hash.slice(1)).get('dock') === '1'
  const [expanded, setExpanded] = useState(previewTab !== undefined || previewWelcome || previewTour)
  const [tab, setTab] = useState<Tab>(previewTab ?? 'Today')
  // One bar for everything: text that parses as a command is a command, anything else searches apps (or the clipboard).
  const [input, setInput] = useState('')
  const [barFocused, setBarFocused] = useState(false)
  const [items, setItems] = useState<LauncherItem[]>([])
  const [selected, setSelected] = useState(0)
  // Launch with nothing typed: 'home' (pinned and recent apps, recent files) or 'all' (every app, A to Z).
  // Dev preview: &view=all opens on the A to Z list.
  const [launchView, setLaunchView] = useState<'home' | 'all'>(() => (new URLSearchParams(location.hash.slice(1)).get('view') === 'all' ? 'all' : 'home'))

  // The panel stays open while the pointer is over the notch OR something holds it open: a focused input
  // ('search', 'command', 'todo') or an on-screen confirmation ('power-confirm').
  // `evaluate` is the single place that decides open vs. start-the-collapse-timer.
  const pointerInside = useRef(false)
  // While a Windows notification is showing, the pointer over it reveals Dismiss and Open instead of opening the panel.
  const toastNoteRef = useRef(false)
  const toastHoverRef = useRef(false)
  const showNextRef = useRef<() => void>(() => undefined)
  const toastTimerRef = useRef<number | undefined>(undefined)
  const holds = useRef(new Set<string>())
  const isOpen = useRef(previewTab !== undefined || previewWelcome || previewTour)
  const collapseMs = useRef(COLLAPSE_DELAY_MS) // replaced by the saved setting once it loads
  const openOnClick = useRef(false) // Settings: the closed notch opens on a click, not on hover
  const overClosed = useRef(false) // click mode: pointer is on the closed notch, so the window takes the click
  const [clickMode, setClickMode] = useState(false)
  const timer = useRef<number | undefined>(undefined)

  // The open notch takes the height of what the current tab shows (capped at NOTCH.expanded.height), so the box
  // fits the content instead of stretching it; the spring animates between tabs.
  const panelRef = useRef<HTMLDivElement>(null)
  const [panelHeight, setPanelHeight] = useState<number>(NOTCH.expanded.height)
  useEffect(() => {
    const el = panelRef.current
    if (!el) return
    const ro = new ResizeObserver(() => setPanelHeight(Math.ceil(el.offsetHeight)))
    ro.observe(el)
    return () => ro.disconnect()
  }, [])

  // Auto-hide: off-screen until the pointer rests on the top edge. `visibility` mirrors the saved setting.
  const [visibility, setVisibility] = useState<'always' | 'auto' | 'smart'>('always')
  // Smart hide: a window of another app is under the pill. Then the notch acts like auto-hide (it comes back on a rest at
  // the top edge); with nothing under it, it stays up. Leaving is delayed a moment so dragging a window past never blinks it.
  const [covered, setCovered] = useState(false)
  const coveredRef = useRef(false)
  const uncoverTimer = useRef<number | undefined>(undefined)
  // A full-screen window on the notch's display hides the notch the same way auto-hide does.
  const [fullscreen, setFullscreen] = useState(false)
  const fullscreenRef = useRef(false)
  const [revealed, setRevealed] = useState(false)
  const visibilityRef = useRef<'always' | 'auto' | 'smart'>('always')
  const revealedRef = useRef(false)
  const edgeTimer = useRef<number | undefined>(undefined)
  const hideTimer = useRef<number | undefined>(undefined)

  const hold = useCallback((name: string, on: boolean): void => {
    if (on) holds.current.add(name)
    else holds.current.delete(name)
  }, [])

  const setInteractive = useCallback((interactive: boolean): void => {
    window.overlay.setInteractive(interactive)
  }, [])

  const evaluate = useCallback((): void => {
    if (pointerInside.current || holds.current.size > 0) {
      window.clearTimeout(timer.current)
      timer.current = undefined
      if (!isOpen.current) {
        isOpen.current = true
        setInteractive(true)
        setExpanded(true)
      }
      return
    }
    if (!isOpen.current || timer.current !== undefined) return
    // Collapse (and go click-through again) only after the pointer has stayed out for the delay.
    timer.current = window.setTimeout(() => {
      timer.current = undefined
      if (pointerInside.current || holds.current.size > 0) return
      isOpen.current = false
      overClosed.current = false
      setExpanded(false)
      setInput('')
      setLaunchView('home')
      setInteractive(false)
    }, collapseMs.current)
  }, [setInteractive])

  const [dndUntil, setDndUntil] = useState(0)
  const [language, setLang] = useState<Language>('en')
  setLanguage(language)
  const [activeHotkey, setActiveHotkey] = useState<string | null>(null)
  const [accentName, setAccentName] = useState('mint')

  // --- first-run tour: holds the panel open until finished or skipped ---
  const [welcome, setWelcome] = useState(false)
  const startWelcome = useCallback((): void => {
    setWelcome(true)
    hold('welcome', true)
    evaluate()
  }, [hold, evaluate])
  const finishWelcome = useCallback((): void => {
    setWelcome(false)
    hold('welcome', false)
    void window.overlay.setSettings({ welcomed: true, accent: accentRef.current, seenVersion: versionRef.current })
    evaluate()
  }, [hold, evaluate])
  // --- tour of what's new, after an update that has one (or from Settings) ---
  const [tour, setTour] = useState<string | null>(previewTour ? '1.4.0' : null)
  const startTour = useCallback((version: string): void => {
    setTour(version)
    hold('welcome', true)
    evaluate()
  }, [hold, evaluate])
  const finishTour = useCallback((): void => {
    setTour(null)
    hold('welcome', false)
    evaluate()
  }, [hold, evaluate])
  const accentRef = useRef('mint')
  const versionRef = useRef('')
  // Set once pushToast exists (further down); called from the settings load above.
  const announceUpdate = useRef<(version: string, from: string) => void>(() => undefined)
  const pushToastRef = useRef<(t: Omit<Toast, 'id'>) => void>(() => undefined)
  accentRef.current = accentName
  const [place, setPlace] = useState<string | null>(null)
  const [dockOn, setDockOn] = useState(false)
  const [shinjiOn, setShinjiOn] = useState(false)
  const [shinjiPill, setShinjiPill] = useState(false)
  const [shinjiRes, setShinjiRes] = useState<ShinjiResult | null>(null)
  const barTabs: readonly Tab[] = shinjiOn ? BAR_TABS : BAR_TABS.filter((t) => t !== 'Shinji')
  const applySettings = useCallback((s: Settings): void => {
    collapseMs.current = s.collapseMs
    openOnClick.current = s.openOnClick
    setClickMode(s.openOnClick)
    void resolveAccent(s.accent).then(applyAccent)
    setDndUntil(s.dndUntil)
    setLang((new URLSearchParams(location.hash.slice(1)).get('lang') as Language | null) ?? s.language)
    setPlace(s.place ? `${s.place.lat},${s.place.lon}` : null)
    setDockOn(previewParam ? previewDock : s.hideTaskbar)
    setShinjiOn(s.shinji || previewTab === 'Shinji')
    setShinjiPill(s.shinjiPill || previewParam === 'ShinjiPill')
    if (!s.shinji && previewTab !== 'Shinji') setTab((t) => (t === 'Shinji' ? 'Today' : t))
    // A preview of the collapsed pill must show it, whatever the saved visibility is.
    const v = previewParam ? 'always' : s.visibility
    visibilityRef.current = v
    setVisibility(v)
  }, [])

  // Settings hands back what main registered too, so the shortcut list and the welcome stay current.
  const onSettingsSaved = useCallback((s: Settings, hotkey: string | null): void => {
    applySettings(s)
    setActiveHotkey(hotkey)
  }, [applySettings])

  useEffect(() => {
    void window.overlay.getSettings().then((r) => {
      applySettings(r.settings)
      setActiveHotkey(r.activeHotkey)
      setAccentName(r.settings.accent)
      versionRef.current = r.version
      // After an update (not on a first run, which gets the tour): say once what's new.
      if (r.settings.welcomed && r.settings.seenVersion !== r.version && !previewParam) {
        // An automatic update can finish while nobody is at the PC: wait until someone is, then say it.
        void window.overlay.whenPresent().then(() => window.setTimeout(() => announceUpdate.current(r.version, r.settings.seenVersion), 2500))
        void window.overlay.setSettings({ seenVersion: r.version })
      }
      // Once, a few days in: ask for a review (never over a game, and not on top of the update note).
      const at = r.settings.reviewAt
      if (r.settings.welcomed && at > 0 && !previewParam) {
        window.setTimeout(() => {
          void window.overlay.whenPresent().then(() =>
            window.setTimeout(() => {
              if (fullscreenRef.current) return // try again next start
              void window.overlay.setSettings({ reviewAt: -1 })
              pushToastRef.current({ icon: 'star', title: tr('Enjoying Gabay?'), sub: tr('Rate it in Settings › Rate Gabay'), tone: 'accent', ms: 8000 })
            }, 15_000)
          )
        }, Math.min(Math.max(0, at - Date.now()), 2_000_000_000))
      }
      // First run: open straight into the tour (never in screenshot previews, except the tour's own).
      if (previewWelcome || (!r.settings.welcomed && !previewParam)) startWelcome()
    })
  }, [applySettings])

  // Slide the notch away again once the pointer is gone, nothing holds the panel open and it isn't expanded.
  const scheduleHide = useCallback((): void => {
    window.clearTimeout(hideTimer.current)
    hideTimer.current = window.setTimeout(() => {
      hideTimer.current = undefined
      if (pointerInside.current || isOpen.current || holds.current.size > 0) return
      revealedRef.current = false
      setRevealed(false)
    }, HIDE_DELAY_MS)
  }, [])

  useEffect(() => {
    // The hit area is the notch's CURRENT rect, so it follows the spring as the notch grows/shrinks.
    // While click-through, Electron forwards mousemove only, which is all this needs.
    const onMove = (e: MouseEvent): void => {
      const r = notchRef.current?.getBoundingClientRect()
      if (!r) return
      const inside = e.clientX >= r.left && e.clientX <= r.right && e.clientY >= r.top && e.clientY <= r.bottom
      if (toastNoteRef.current && !isOpen.current) {
        // over a notification toast: show its buttons (the window must take clicks), and keep the toast up
        pointerInside.current = false
        if (inside !== toastHoverRef.current) {
          toastHoverRef.current = inside
          setInteractive(inside)
          window.clearTimeout(toastTimerRef.current)
          window.clearTimeout(toastTimer.current)
          if (!inside) toastTimerRef.current = window.setTimeout(() => showNextRef.current(), 1800)
        }
      } else if (openOnClick.current && !isOpen.current) {
        // Click mode: hovering only makes the closed notch take the click; opening happens in onClick below.
        pointerInside.current = false
        if (inside !== overClosed.current) {
          overClosed.current = inside
          setInteractive(inside)
        }
        evaluate()
      } else {
        pointerInside.current = inside
        evaluate()
      }

      // Over a full-screen game or video the top edge belongs to the app (games scroll and aim there); only the hotkey opens Gabay.
      const parked = visibilityRef.current === 'auto' || (visibilityRef.current === 'smart' && coveredRef.current)
      if (!parked && !fullscreenRef.current) return
      if (!revealedRef.current) {
        if (fullscreenRef.current) return
        // Reveal only on a rest at the very top edge within the notch's width, never on a pass through to a tab.
        const atEdge = e.clientY <= 3 && Math.abs(e.clientX - window.innerWidth / 2) <= NOTCH.collapsed.width / 2 + 24
        if (!atEdge) {
          window.clearTimeout(edgeTimer.current)
          edgeTimer.current = undefined
        } else if (edgeTimer.current === undefined) {
          edgeTimer.current = window.setTimeout(() => {
            edgeTimer.current = undefined
            revealedRef.current = true
            setRevealed(true)
            scheduleHide()
          }, REVEAL_DWELL_MS)
        }
      } else if (pointerInside.current || overClosed.current || isOpen.current) {
        window.clearTimeout(hideTimer.current)
        hideTimer.current = undefined
      } else if (hideTimer.current === undefined) {
        scheduleHide()
      }
    }
    // Pointer left the whole window while interactive: no mousemove will follow, so treat as outside.
    const onLeave = (): void => {
      pointerInside.current = false
      if (overClosed.current) {
        overClosed.current = false
        setInteractive(false)
      }
      window.clearTimeout(edgeTimer.current)
      edgeTimer.current = undefined
      evaluate()
      if (revealedRef.current) scheduleHide()
    }
    // Global hotkey: open and put the caret in the search field, even with the pointer elsewhere.
    const offFullscreen = window.overlay.onFullscreen((fs) => {
      fullscreenRef.current = fs
      setFullscreen(fs)
      if (fs && revealedRef.current) scheduleHide()
      if (fs) {
        // The pointer may be what held the panel open; a full-screen app in front means it no longer is.
        pointerInside.current = false
        evaluate()
      }
    })
    const offCovered = window.overlay.onCovered((c) => {
      window.clearTimeout(uncoverTimer.current)
      if (c) {
        coveredRef.current = true
        setCovered(true)
      } else {
        uncoverTimer.current = window.setTimeout(() => {
          coveredRef.current = false
          setCovered(false)
        }, 450)
      }
    })
    // The Start menu opened (the taskbar is hidden): come up with it on Launch, where the dock and tray icons are, and
    // stay while it is open. No focus is taken, so Start stays open; a click on Gabay closes Start and keeps Gabay.
    const offStart = window.overlay.onStart((open) => {
      // Only when Start is what opens Gabay: an already open panel (a note half typed) keeps its tab.
      if (open && !isOpen.current) setTab('Launch')
      hold('start', open)
      evaluate()
    })
    // The hotkey opens Launch with the caret in its search field.
    const offSummon = window.overlay.onSummon(() => {
      setTab('Launch')
      // after the tab has rendered, so the field exists even when Gabay was open on another tab
      window.setTimeout(() => inputRef.current?.focus(), 60)
      evaluate()
    })
    // The Windows key was tapped while Gabay is open: close it, whatever kept it open but a tour or the welcome.
    const offDismiss = window.overlay.onDismiss(() => {
      ;(document.activeElement as HTMLElement | null)?.blur?.()
      for (const h of [...holds.current]) if (h !== 'welcome') holds.current.delete(h)
      pointerInside.current = false
      evaluate()
    })
    // The PC is locking: the panel closes and lets go of the mouse, whatever kept it open (a half-typed note, a menu,
    // a confirmation). Only a tour stays where it was, to finish after unlocking.
    const offLock = window.overlay.onLock((locked) => {
      // Back from the lock screen with a tour still open: it takes clicks again (locking made the window click-through).
      if (!locked) {
        if (isOpen.current) setInteractive(true)
        return
      }
      ;(document.activeElement as HTMLElement | null)?.blur?.()
      for (const h of [...holds.current]) if (h !== 'welcome') holds.current.delete(h)
      pointerInside.current = false
      if (toastHoverRef.current) {
        toastHoverRef.current = false
        setInteractive(false)
      }
      evaluate()
    })

    document.addEventListener('mousemove', onMove)
    document.documentElement.addEventListener('mouseleave', onLeave)
    return () => {
      window.clearTimeout(timer.current)
      window.clearTimeout(edgeTimer.current)
      window.clearTimeout(hideTimer.current)
      offSummon()
      offDismiss()
      offLock()
      offStart()
      offFullscreen()
      offCovered()
      window.clearTimeout(uncoverTimer.current)
      document.removeEventListener('mousemove', onMove)
      document.documentElement.removeEventListener('mouseleave', onLeave)
    }
  }, [evaluate, scheduleHide, hold, setInteractive])

  const onConfirming = useCallback(
    (confirming: boolean): void => {
      hold('power-confirm', confirming)
      evaluate()
    },
    [evaluate, hold]
  )

  // After a power action was sent, drop all holds and let the panel close.
  const onPowerDone = useCallback((): void => {
    holds.current.clear()
    pointerInside.current = false
    evaluate()
  }, [evaluate])

  const onTodoHold = useCallback(
    (held: boolean): void => {
      hold('todo', held)
      evaluate()
    },
    [evaluate, hold]
  )

  // --- clock (collapsed pill): re-render once a minute, aligned to the minute boundary ---
  const fmtClock = (): string => new Date().toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })
  const [clock, setClock] = useState(fmtClock)
  useEffect(() => {
    let id: number
    const next = (): void => {
      setClock(fmtClock())
      id = window.setTimeout(next, 60_000 - (Date.now() % 60_000) + 50)
    }
    id = window.setTimeout(next, 60_000 - (Date.now() % 60_000) + 50)
    return () => window.clearTimeout(id)
  }, [])

  const focusTimer = useFocusTimer()
  // Desktops have no battery: Chromium then reports a full one that's always charging, so Gabay asks Windows instead.
  const rawBattery = useBattery()
  const [hasBattery, setHasBattery] = useState(true)
  const [hasWifi, setHasWifi] = useState(true)
  useEffect(() => {
    let tries = 0
    let id = 0
    const ask = (): void => {
      void window.overlay.hardware().then(
        (hw) => {
          if (hw) {
            setHasBattery(hw.battery)
            setHasWifi(hw.wifi)
          }
          else if (++tries < 10) id = window.setTimeout(ask, 3000)
        },
        () => undefined
      )
    }
    ask()
    return () => window.clearTimeout(id)
  }, [])
  const battery = hasBattery ? rawBattery : null

  // --- toasts: the collapsed notch grows for a moment (notification, new track, charging, meeting, update) ---
  const [toast, setToast] = useState<Toast | null>(null)
  const toastRef = useRef(toast)
  toastRef.current = toast
  const dndRef = useRef(false)
  const queue = useRef<Toast[]>([])
  const toastId = useRef(1)
  const toastTimer = useRef<number | undefined>(undefined)
  // Whether a toast is on screen right now. A ref, not the state: two toasts pushed in the same tick must not both
  // think the notch is free (the second would replace the first before it was ever seen).
  const showing = useRef(false)
  const expandedRef = useRef(expanded)
  expandedRef.current = expanded
  const tabRef = useRef(tab)
  tabRef.current = tab
  // Recent Windows notifications, newest first. In memory only (never saved), capped.
  const [inbox, setInbox] = useState<InboxItem[]>([])
  const [unseen, setUnseen] = useState(previewDock ? 3 : 0) // previews of the dock show a few, for the bell's badge
  const inboxKey = useRef(1)
  const showNext = useCallback((): void => {
    window.clearTimeout(toastTimer.current)
    if (toastHoverRef.current) { toastHoverRef.current = false; window.overlay.setInteractive(false) }
    // While the panel is open a toast would be hidden; keep the queue until it closes.
    const next = expandedRef.current ? null : (queue.current.shift() ?? null)
    showing.current = next !== null
    toastNoteRef.current = next?.noteId !== undefined
    setToast(next)
    if (next) toastTimer.current = window.setTimeout(() => (toastHoverRef.current ? undefined : showNext()), next.ms ?? 4200)
  }, [])
  showNextRef.current = showNext
  const pushToast = useCallback(
    (t: Omit<Toast, 'id'>): void => {
      // Nothing pops over a full-screen video or game; the newest few wait their turn, older ones drop.
      if (fullscreenRef.current) return
      // Do not disturb: no pop-ups at all, except alarms and the result of what the user just did.
      if (dndRef.current && !t.breaksQuiet) return
      queue.current = [...queue.current, { ...t, id: toastId.current++ }].slice(-3)
      if (!showing.current) showNext()
    },
    [showNext]
  )
  pushToastRef.current = pushToast

  useEffect(() => {
    if (!expanded && !showing.current && queue.current.length) showNext()
  }, [expanded, showNext])
  useEffect(() => () => window.clearTimeout(toastTimer.current), [])

  announceUpdate.current = (version: string, from: string): void => {
    const t = tourBetween(from, version)
    if (t) {
      // never over a game or video: try again in a while
      if (fullscreenRef.current) {
        window.setTimeout(() => announceUpdate.current(version, from), 60_000)
        return
      }
      startTour(t)
      return
    }
    const items = notesFor(version)
    pushToast({
      icon: 'sparkles',
      label: tr('Updated to Gabay {0}', version),
      title: items[0],
      sub: items.length > 1 ? tr("And {0} more in Settings › What's new", items.length - 1) : undefined,
      tone: 'accent',
      ms: 7000
    })
  }

  // --- now playing (live activity in the pill; a toast when the track changes) ---
  const [media, setMedia] = useState<LiveMedia | null>(null)
  const lastTrack = useRef<string | null>(null)
  useEffect(() => {
    const take = (m: LiveMedia | null): void => {
      setMedia(m)
      const key = m ? `${m.title}|${m.artist}` : null
      if (m?.playing && key && lastTrack.current !== null && key !== lastTrack.current && m.title)
        pushToast({ icon: 'music', art: m.art || undefined, title: m.title, sub: m.artist, label: tr('Now playing'), ms: 3200 })
      if (key) lastTrack.current = key
    }
    // Dev preview of the grown pill: sample data, never real events.
    if (previewParam === 'Toast')
      setToast({ id: 0, icon: 'zap', title: tr('Charging'), sub: '76%', ring: 0.76, tone: 'accent', ms: 60_000 })
    if (previewParam === 'WhatsNew')
      setToast({ id: 0, icon: 'sparkles', label: tr('Updated to Gabay 0.32.0'), title: notesFor('0.32.0')[0], sub: tr('And 3 more in Settings › What\'s new'), tone: 'accent', ms: 60_000 })
    if (previewParam === 'Note')
      {
        // &hover shows the buttons that normally appear when the pointer is over the toast
        if (new URLSearchParams(location.hash.slice(1)).has('hover')) document.documentElement.setAttribute('data-preview-hover', '')
        setToast({ id: 0, icon: 'message-square', noteId: 1, label: tr('Messenger'), title: 'Trisha', sub: tr('are you coming tonight? we are at the usual place'), ms: 60_000 })
      }
    if (previewParam === 'Inbox')
      setInbox([
        { key: 1, id: 1, app: 'Messenger', title: 'Trisha', body: 'are you coming tonight? we are at the usual place', at: Date.now() - 120_000 },
        { key: 2, id: 2, app: 'Outlook', title: 'Weekly report due', body: null, at: Date.now() - 600_000 },
        { key: 3, id: 3, app: 'Messenger', title: 'Paolo', body: 'sent a photo', at: Date.now() - 900_000 },
        { key: 4, id: 4, app: 'Messenger', title: 'Trisha', body: 'hey! free later?', at: Date.now() - 1_800_000 },
        { key: 5, id: 5, app: 'Messenger', title: 'Family', body: 'Mama: dinner at 7', at: Date.now() - 3_000_000 },
        { key: 6, id: 6, app: 'Discord', title: 'Server', body: 'Someone mentioned you in #general: the patch notes are up, take a look when you can', at: Date.now() - 7_200_000 }
      ])
    if (previewParam === 'Live')
      setMedia({ title: tr('Weightless'), artist: 'Marconi Union', app: 'Spotify.exe', playing: true, duration: 480, art: '' })
    // &demo (dev preview only): a running timer and stopwatch and sample weather, for screenshots.
    if (new URLSearchParams(location.hash.slice(1)).has('demo')) {
      setWeather({ place: 'Iloilo City', temp: 31, code: 2, day: true, high: 33, low: 26, at: 0 })
      timers.add(5)
      timers.add(25)
      timers.swToggle()
    }
    if (previewParam === 'Busy') {
      setWeather({ place: 'Iloilo', temp: 31, code: 2, day: true, high: 33, low: 26, at: 0 })
      setDndUntil(-1)
      setPrivacy({ mic: [], cam: ['Camera'] })
      setDownload({ name: 'setup.exe', bytes: 48_000_000 })
    }
    if (previewParam) return
    void window.overlay.mediaGet().then((m) => {
      setMedia(m)
      lastTrack.current = m ? `${m.title}|${m.artist}` : ''
    })
    const offMedia = window.overlay.onMedia(take)
    const offNote = window.overlay.onNote((n) => {
      const seen = expandedRef.current && tabRef.current === 'Inbox'
      setInbox((l) => [{ key: inboxKey.current++, id: n.id, app: n.app, title: n.title, body: n.body, at: Date.now() }, ...l].slice(0, 50))
      if (!seen) setUnseen((u) => u + 1)
      if (n.quiet || dndRef.current) return
      if (n.sound && !fullscreenRef.current) noteChime() // a toast is held back over a game or video, and so is its sound
      pushToast({
        icon: 'message-square',
        noteId: n.id,
        label: n.app,
        title: n.title ?? n.app,
        sub: n.body ?? (n.title ? undefined : tr('New notification')),
        tone: 'plain',
        ms: 5200
      })
    })
    const offUpdate = window.overlay.onUpdate((u) =>
      pushToast({ icon: 'download', title: tr('Gabay {0} is available', u.version), sub: tr('Install it from Settings'), tone: 'accent', ms: 6000 })
    )
    return () => {
      offMedia()
      offNote()
      offUpdate()
    }
  }, [pushToast])

  // --- do not disturb: silences notification toasts until a time, or until turned off (-1) ---
  const [dndTick, setDndTick] = useState(0)
  const dndOn = dndUntil === -1 || Date.now() < dndUntil
  dndRef.current = dndOn
  // Turning it on clears what is waiting and closes a toast that would not have been let through.
  useEffect(() => {
    if (!dndOn) return
    queue.current = queue.current.filter((t) => t.breaksQuiet)
    if (showing.current && !toastRef.current?.breaksQuiet) showNext()
  }, [dndOn, showNext])
  useEffect(() => {
    if (dndUntil <= 0) return
    const ms = dndUntil - Date.now()
    if (ms <= 0) return
    const id = window.setTimeout(() => setDndTick((t) => t + 1), Math.min(ms + 50, 2 ** 31 - 1))
    return () => window.clearTimeout(id)
  }, [dndUntil, dndTick])
  const setDnd = useCallback((until: number): void => {
    setDndUntil(until)
    void window.overlay.setSettings({ dndUntil: until })
  }, [])

  // --- weather (Settings > Weather): every 20 minutes and whenever the place changes ---
  const [weather, setWeather] = useState<Weather | null>(null)
  useEffect(() => {
    if (previewParam) return
    if (!place) {
      setWeather(null)
      return
    }
    const load = (): void => void window.overlay.weatherGet().then(setWeather, () => undefined)
    load()
    const id = window.setInterval(load, 20 * 60_000)
    return () => window.clearInterval(id)
  }, [place])

  // --- open apps (while the Windows taskbar is hidden) ---
  const [wins, setWins] = useState<DockApp[]>(previewDock ? SAMPLE_WINS : [])
  useEffect(() => {
    if (previewParam) return
    return window.overlay.onWindows(setWins)
  }, [])
  useEffect(() => {
    if (expanded && dockOn && !previewParam) void window.overlay.windowsGet().then(setWins, () => undefined)
  }, [expanded, dockOn])
  const [tray, setTray] = useState<TrayIcon[]>(previewDock ? SAMPLE_TRAY : [])
  useEffect(() => {
    if (previewParam) return
    return window.overlay.onTray(setTray)
  }, [])
  useEffect(() => {
    if (expanded && dockOn && !previewParam) void window.overlay.trayGet().then(setTray, () => undefined)
  }, [expanded, dockOn])
  const attention = dockOn && wins.some((a) => a.wins.some((w) => w.attention))

  // --- camera / microphone dot, downloads ---
  const [privacy, setPrivacy] = useState<{ mic: string[]; cam: string[] }>({ mic: [], cam: [] })
  const [download, setDownload] = useState<DownloadState | null>(null)
  useEffect(() => {
    if (previewParam) return
    const offPriv = window.overlay.onPrivacy(setPrivacy)
    const offDl = window.overlay.onDownload(setDownload)
    const offDone = window.overlay.onDownloadDone((name) =>
      pushToast({ icon: 'download', label: tr('Download complete'), title: name, sub: tr('In your Downloads folder'), tone: 'accent' })
    )
    return () => {
      offPriv()
      offDl()
      offDone()
    }
  }, [pushToast])

  // --- a Gabay update downloading: its progress in the pill, from Install in Settings or the automatic install ---
  const [updating, setUpdating] = useState<UpdateProgress | null>(null)
  useEffect(() => {
    // Dev preview of the pill mid-download: sample numbers, never a real download.
    if (previewParam === 'Updating') setUpdating({ version: '1.6.2', phase: 'downloading', received: 47_000_000, total: 112_000_000 })
    if (previewParam) return
    // Already running (the page was reloaded mid-download): pick it up.
    void window.overlay.updateGet(false).then((r) => setUpdating(r.progress && r.progress.phase !== 'failed' ? r.progress : null), () => undefined)
    return window.overlay.onUpdateProgress((p) => {
      if (p.phase !== 'failed') return setUpdating(p)
      setUpdating(null)
      pushToast({ icon: 'download', title: tr("The update couldn't be downloaded"), sub: tr('Try again from Settings'), tone: 'plain', ms: 6000 })
    })
  }, [pushToast])

  // --- timers, stopwatch, focus timer: a chime and a toast when one ends ---
  const timers = useTimers((c) => {
    chime()
    pushToast({ icon: 'timer', label: tr('Timer done'), title: c.label, tone: 'accent', ms: 8000, breaksQuiet: true })
  })
  const focusDone = useRef(false)
  useEffect(() => {
    if (focusTimer.status === 'done' && !focusDone.current) {
      chime()
      pushToast({ icon: 'timer', label: tr('Focus timer'), title: tr('Time is up'), sub: tr('Take a short break'), tone: 'accent', ms: 8000, breaksQuiet: true })
    }
    focusDone.current = focusTimer.status === 'done'
  }, [focusTimer.status, pushToast])

  // --- screen recording and screenshots ---
  const recorder = useRecorder((ok) =>
    pushToast(
      ok
        ? { icon: 'video', label: tr('Recording saved'), title: tr('Videos › Gabay'), tone: 'accent', breaksQuiet: true }
        : { icon: 'video', title: tr('Couldn\'t record the screen'), sub: tr('Try again in a moment'), tone: 'warn', breaksQuiet: true }
    )
  )
  const [recTick, setRecTick] = useState(0)
  useEffect(() => {
    if (recorder.startedAt === null) return
    const id = window.setInterval(() => setRecTick((t) => t + 1), 1000)
    return () => window.clearInterval(id)
  }, [recorder.startedAt])
  void recTick
  const takeShot = useCallback(async (): Promise<void> => {
    const r = await window.overlay.screenshot().catch(() => null)
    pushToast(
      r
        ? { icon: 'image', art: r.thumb, label: tr('Screenshot saved'), title: tr('Copied to the clipboard'), sub: tr('Pictures › Screenshots'), tone: 'accent', breaksQuiet: true }
        : { icon: 'image', title: tr('Couldn\'t take a screenshot'), tone: 'warn', breaksQuiet: true }
    )
  }, [pushToast])

  // --- battery: plugged in, fully charged, low ---
  const lastBattery = useRef<{ charging: boolean; level: number } | null>(null)
  useEffect(() => {
    if (!battery) return
    const prev = lastBattery.current
    lastBattery.current = { charging: battery.charging, level: battery.level }
    if (!prev) return
    const pct = Math.round(battery.level * 100)
    if (battery.charging && !prev.charging)
      pushToast({ icon: 'zap', title: tr('Charging'), sub: `${pct}%`, ring: battery.level, tone: 'accent', ms: 3200 })
    else if (battery.charging && battery.level >= 1 && prev.level < 1)
      pushToast({ icon: 'battery-full', title: tr('Fully charged'), sub: tr('You can unplug'), tone: 'accent' })
    else if (!battery.charging)
      for (const at of [0.2, 0.1])
        if (battery.level <= at && prev.level > at)
          pushToast({ icon: 'battery-warning', title: tr('Low battery'), sub: tr('{0}% left · plug in soon', pct), ring: battery.level, tone: 'warn', ms: 6000 })
  }, [battery, pushToast])

  // --- calendar heads-up: once per event, 10 minutes before it starts ---
  const warned = useRef(new Set<string>())
  useEffect(() => {
    const check = async (): Promise<void> => {
      const a = await window.overlay.calendarGet(false).catch(() => null)
      if (!a?.connected) return
      const now = Date.now()
      for (const ev of a.events) {
        const key = `${ev.title}|${ev.start}`
        const mins = Math.round((ev.start - now) / 60_000)
        if (ev.allDay || mins < 0 || mins > 10 || warned.current.has(key)) continue
        warned.current.add(key)
        pushToast({
          icon: 'calendar',
          label: mins <= 0 ? tr('Starting now') : tr('In {0} min', mins),
          title: ev.title,
          sub: ev.location || new Date(ev.start).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' }),
          tone: 'accent',
          ms: 7000
        })
      }
    }
    void check()
    const id = window.setInterval(() => void check(), 60_000)
    return () => window.clearInterval(id)
  }, [pushToast])

  // --- gestures on the open notch: scroll over the tab bar for volume, middle-click to play/pause ---
  const [hud, setHud] = useState<number | null>(null)
  const hudTimer = useRef<number | undefined>(undefined)
  const onTabsWheel = (e: React.WheelEvent): void => {
    const delta = Math.abs(e.deltaY) >= Math.abs(e.deltaX) ? -e.deltaY : e.deltaX
    if (!delta) return
    void window.overlay.volumeNudge(Math.sign(delta) * 4).then((r) => {
      if (!r) return
      setHud(r.volume)
      window.clearTimeout(hudTimer.current)
      hudTimer.current = window.setTimeout(() => setHud(null), 1100)
    })
  }
  const onMiddleClick = (e: React.MouseEvent): void => {
    if (e.button !== 1) return
    e.preventDefault()
    void window.overlay.mediaCommand('toggle')
  }

  // Network type for the pill: read on start, when Windows reports going on/offline, and whenever the notch opens or
  // is revealed. No timer: the collapsed notch does no work of its own.
  const [net, setNet] = useState<NetKind>('wifi')
  const refreshNet = useCallback((): void => {
    void window.overlay.networkKind().then(setNet, () => undefined)
  }, [])
  useEffect(() => {
    refreshNet()
    // Once more after the helper is up: it tells wired from Wi-Fi when both are connected.
    const later = window.setTimeout(refreshNet, 8000)
    window.addEventListener('online', refreshNet)
    window.addEventListener('offline', refreshNet)
    return () => {
      window.clearTimeout(later)
      window.removeEventListener('online', refreshNet)
      window.removeEventListener('offline', refreshNet)
    }
  }, [refreshNet])
  useEffect(() => {
    if (expanded || revealed) refreshNet()
  }, [expanded, revealed, refreshNet])
  const [todoVersion, setTodoVersion] = useState(0)

  // --- commands: same actions as the buttons ---
  const [powerRequest, setPowerRequest] = useState<PowerAction | null>(null)

  const commandActions: CommandActions = {
    startTimer: focusTimer.start,
    pauseTimer: focusTimer.pause,
    resetTimer: focusTimer.reset,
    addTodo: async (text) => {
      await window.overlay.addTodo(text)
      setTodoVersion((v) => v + 1)
    },
    openApp: async (name) => {
      const top = (await window.overlay.searchApps(name))[0]
      return top ? window.overlay.launchApp(top.id) : false
    },
    power: (action) => {
      if (action === 'restart' || action === 'shutdown') {
        // Destructive: never run from a typed line. Open the Power tab's confirmation instead.
        setTab('Power')
        setPowerRequest(action)
      } else {
        void window.overlay.runPower(action).then(onPowerDone)
      }
    },
    clearClips: () => window.overlay.clearClips(),
    goTab: (name) => {
      const t = TABS.find((x) => x.toLowerCase() === name.toLowerCase())
      if (t) setTab(t)
      return !!t
    }
  }
  const parsed = tab === 'Launch' ? parseCommand(input, commandActions) : null
  const query = input // the clipboard filter and app search both read the raw text

  // App results show on every tab except Clipboard, but only for text that is not a command.
  // The bar lives on Launch (apps and commands) and Clipboard (filter) only; other tabs show just their content.
  const hasBar = !welcome && !tour && (tab === 'Launch' || tab === 'Clipboard')
  // React doesn't fire onBlur for an input that unmounts while focused, so release its hold here, or the panel
  // could never collapse after switching from Launch to a tab without the bar.
  useEffect(() => {
    if (hasBar || !holds.current.has('input')) return
    hold('input', false)
    setBarFocused(false)
    evaluate()
  }, [hasBar, hold, evaluate])
  const showResults = expanded && tab === 'Launch' && !parsed
  // Typed text always searches; with nothing typed, Launch shows its home list or the A to Z list.
  const launchMode: 'search' | 'home' | 'all' = query.trim() ? 'search' : launchView
  // Stale responses are dropped so a slow reply can't overwrite a newer query. Apps come at once; files (from Windows'
  // search index) follow after a short pause in typing, below the apps. Either can answer first (the first app search
  // builds the index), so each answer shows both lists as they stand. The home list waits briefly for the recent files
  // too, so it appears whole instead of growing a moment later.
  useEffect(() => {
    if (!showResults) return
    let stale = false
    if (launchMode === 'all') {
      window.overlay.allApps().then(
        (r) => {
          if (stale) return
          setItems(r)
          setSelected(0)
        },
        () => undefined
      )
      return () => {
        stale = true
      }
    }
    const home = launchMode === 'home'
    if (query.trim().startsWith(':')) {
      // emoji: the typed text after the colon; Enter copies the glyph (launch)
      setItems(findEmoji(query).map((e) => ({ id: e.glyph, name: e.name, starred: false, kind: 'emoji' as const })))
      setSelected(0)
      return
    }
    const hits = findSettings(query) // Windows Settings pages matched by name: shown after the apps
    let apps: LauncherItem[] | null = null
    let files: LauncherItem[] = []
    let filesIn = !home
    const show = (): void => {
      if (stale || apps === null || !filesIn) return
      if (home) setItems([...apps, ...files, { id: '__all', name: tr('All apps'), starred: false, kind: 'all' }])
      else setItems([...apps, ...hits, ...files.slice(0, Math.max(3, 10 - apps.length - hits.length))]) // files fill up to about ten rows, at least 3; the list scrolls past that
    }
    window.overlay.searchApps(query).then((r) => {
      apps = r
      if (!stale) setSelected(0)
      show()
    })
    const q = query.trim()
    let t = 0
    if (home) {
      const settle = (): void => {
        filesIn = true
        show()
      }
      t = window.setTimeout(settle, 350) // recent files slow today: show the apps without them, then add them
      void window.overlay.recentFiles().catch(() => []).then((f) => {
        files = f
        settle()
      })
    } else if (q.length >= 2) {
      t = window.setTimeout(() => {
        void window.overlay.searchFiles(q).catch(() => []).then((f) => {
          files = f
          show()
        })
      }, 250)
    }
    return () => {
      stale = true
      window.clearTimeout(t)
    }
  }, [query, showResults, launchMode])

  const release = (): void => {
    setInput('')
    inputRef.current?.blur()
  }

  // After copy-back, release the field and let the panel close.
  const onClipCopied = useCallback(
    (result: ClipCopyResult): void => {
      setInput('')
      inputRef.current?.blur()
      // The panel closes after a copy, as its onCopied callback always intended (a notch held open by the pointer would hide
      // the message below). Toasts show once it is closed.
      isOpen.current = false
      setExpanded(false)
      setLaunchView('home')
      setInteractive(false)
      // Only the cases where the user must paste by hand.
      if (result === 'nohelper') pushToast({ icon: 'copy', title: tr('Copied, not pasted'), sub: tr("Gabay's helper is still starting. Press Ctrl+V yourself."), ms: 4200 })
      if (result === 'nopaste') pushToast({ icon: 'copy', title: tr('Copied, not pasted'), sub: tr("Couldn't paste into that window. Press Ctrl+V yourself."), ms: 4200 })
    },
    [pushToast]
  )

  const launch = async (item: LauncherItem): Promise<void> => {
    if (item.kind === 'all') {
      setLaunchView('all') // the search field keeps the focus, so the arrow keys carry on in the A to Z list
      return
    }
    if (item.kind === 'emoji') {
      // the glyph; the renderer's own clipboard, no IPC. A refused write still closes the panel.
      await navigator.clipboard.writeText(item.id).catch(() => undefined)
      release()
      return
    }
    if (item.kind === 'setting') {
      // main checks the key against its own list; a failed open still closes the panel
      await window.overlay.quickOpen(item.id as SettingsKey).catch(() => false)
      release()
      return
    }
    await window.overlay.launchApp(item.id)
    release()
  }

  const toggleStar = async (item: LauncherItem): Promise<void> => {
    const starred = await window.overlay.toggleStar(item.id)
    setItems((prev) => prev.map((p) => (p.id === item.id ? { ...p, starred } : p)))
  }

  const onInputKey = (e: React.KeyboardEvent<HTMLInputElement>): void => {
    // An IME is composing: Enter and arrows belong to the candidate list, not to the launcher. Some IMEs send the
    // committing Enter after compositionend, with isComposing false but keyCode 229.
    if (e.nativeEvent.isComposing || e.keyCode === 229) return
    const pins = pinnedCount(items, launchMode)
    if (pins > 0 && !query && selected < pins && (e.key === 'ArrowLeft' || e.key === 'ArrowRight')) {
      // inside the pinned tiles the arrows walk the grid
      e.preventDefault()
      setSelected((s) => Math.min(Math.max(s + (e.key === 'ArrowRight' ? 1 : -1), 0), pins - 1))
    } else if (e.key === 'ArrowDown') {
      e.preventDefault()
      // a tile's Down is the tile below it; from the last row it goes on to the first recent row
      setSelected((s) => (s < pins ? (s + PIN_COLS < pins ? s + PIN_COLS : pins) : Math.min(s + 1, Math.max(items.length - 1, 0))))
    } else if (e.key === 'ArrowUp') {
      e.preventDefault()
      setSelected((s) => (s < pins ? Math.max(s - PIN_COLS, 0) : s === pins ? Math.max(Math.floor((pins - 1) / PIN_COLS) * PIN_COLS, 0) : s - 1))
    } else if (e.key === 'Enter') {
      // preventDefault: a confirmation button that autofocuses during this very keydown (restart/shutdown)
      // would otherwise receive the Enter's default action and cancel itself instantly.
      e.preventDefault()
      if (parsed) {
        void Promise.resolve(parsed.run()).then(() => release())
      } else if (showResults && items[selected]) {
        const it = items[selected]
        if (e.ctrlKey && it.kind === 'file') void window.overlay.revealFile(it.id).then(() => release())
        else void launch(it)
      }
    } else if (e.key === 'Escape') {
      // First Esc clears the text, the next leaves the A to Z list, then focus is released so the panel can close.
      if (input) setInput('')
      else if (tab === 'Launch' && launchView === 'all') setLaunchView('home')
      else inputRef.current?.blur()
    }
  }

  // Picking a tab by hand starts it clean: typed text would otherwise keep covering the new tab with app results.
  // The Inbox counts as seen whenever it is on screen (a note that arrived while it sat collapsed must not leave a stale dot).
  useEffect(() => {
    if (expanded && tab === 'Inbox') setUnseen(0)
  }, [expanded, tab])
  const selectTab = useCallback((t: Tab): void => {
    setTab(t)
    if (t === 'Inbox') setUnseen(0)
    setInput('')
    setLaunchView('home')
    // Launch by tab or Ctrl+6 takes the caret, like the Windows Start menu, so typing starts a search at once.
    if (t === 'Launch') window.setTimeout(() => inputRef.current?.focus(), 0)
  }, [])

  // Ctrl+1..9 switch tabs while the panel is open.
  useEffect(() => {
    if (!expanded) return
    const onKey = (e: KeyboardEvent): void => {
      if (!e.ctrlKey || e.altKey || e.shiftKey) return
      const t = barTabs[Number(e.key) - 1]
      if (t) {
        e.preventDefault()
        selectTab(t)
      }
    }
    document.addEventListener('keydown', onKey)
    return () => document.removeEventListener('keydown', onKey)
  }, [expanded, selectTab, barTabs])

  // Collapsed, the notch is the pill, a little wider while media plays, and grows for a toast.
  const showToast = !expanded && toast !== null
  // Only while the pill is on screen: no meter animating behind a full-screen video or an auto-hidden notch.
  const shown = !fullscreen && (visibility === 'always' || (visibility === 'smart' && !covered))
  const onScreen = revealed || shown
  const recording = recorder.startedAt !== null
  // The Shinji hexes: checked only while the pill is on screen (not expanded, hidden, over a full-screen app, or in Do not disturb).
  const shinjiPoll = shinjiPill && !dndOn && !expanded && onScreen
  useEffect(() => {
    if (!shinjiPoll) {
      setShinjiRes(null)
      return
    }
    let dead = false
    let timer: number | undefined
    const tick = async (): Promise<void> => {
      const r = await window.overlay.shinjiStatus().catch(() => null)
      if (dead) return
      setShinjiRes(r)
      timer = window.setTimeout(tick, SHINJI_PILL_POLL_MS)
    }
    void tick()
    return () => {
      dead = true
      window.clearTimeout(timer)
    }
  }, [shinjiPoll])
  const shinjiLook = hexState(shinjiRes)
  const shinjiHexes = shinjiPoll && shinjiLook.cls !== 'off' ? shinjiLook : null // nothing while it is offline or locked
  // Do not disturb keeps the pill to the time: no live activity, weather, battery or other icons.
  const live = !dndOn && !expanded && !showToast && onScreen && (!!media?.playing || !!download || !!updating || recording)
  // The pill is as wide as its two sides need (they are equal, so the clock stays centred): about 12 px per icon.
  const leftPx = dndOn ? 0 : 12 + (live && media?.playing ? 21 : 0) + (weather ? 41 : 0) + (attention ? 12 : 0)
  const rightPx = (battery && !dndOn ? 34 : 0) + (live && (download || updating) ? 52 : live && media?.playing ? 20 : 0) + (privacy.cam.length || privacy.mic.length ? 12 : 0) + (shinjiHexes && !dndOn ? 32 : 0)
  const pillWidth = Math.max(live ? NOTCH.live.width : NOTCH.collapsed.width, 2 * Math.max(leftPx, rightPx) + 104)
  // The dock adds its own height on top of the usual cap, so tall tabs aren't squeezed by it.
  const dockShown = dockOn && !welcome && !tour && (wins.length > 0 || tray.length > 0) && tab === 'Launch' // running apps live on Launch only
  const panelCap = NOTCH.expanded.height + (dockShown ? NOTCH.expanded.dock : 0)
  const size = expanded
    ? { width: NOTCH.expanded.width, height: Math.min(panelHeight, panelCap) }
    : showToast
      ? NOTCH.toast
      : { width: pillWidth, height: NOTCH.collapsed.height }
  const bottomRadius = expanded ? 28 : showToast ? NOTCH.toastBottomRadius : NOTCH.collapsedBottomRadius
  const soonest = timers.countdowns
    .filter((c) => c.endAt !== null)
    .sort((a, b) => (a.endAt ?? 0) - (b.endAt ?? 0))[0]

  let body: React.JSX.Element
  if (tour) {
    body = (
      <UpdateTour
        version={tour}
        onDone={finishTour}
        onOpenSettings={() => {
          setTab('Settings')
          finishTour()
        }}
      />
    )
  } else if (welcome) {
    body = <Welcome hotkey={activeHotkey} accent={accentName} onAccent={setAccentName} onDone={finishWelcome} />
  } else if (showResults) {
    body = (
      <Launcher
        items={items}
        selected={selected}
        mode={launchMode}
        emptyHint={launchMode === 'search' ? tr(query.trim().startsWith(':') ? 'No matching emoji' : 'No matching apps') : tr('Type to search apps. Star one to pin it here.')}
        onHover={setSelected}
        onLaunch={(it) => void launch(it)}
        onToggleStar={(it) => void toggleStar(it)}
        onReveal={(it) => void window.overlay.revealFile(it.id).then(() => release())}
        onBack={() => setLaunchView('home')}
      />
    )
  } else if (expanded && tab === 'Clipboard') {
    body = <ClipboardPanel query={query} onCopied={onClipCopied} />
  } else if (expanded && tab === 'Today') {
    body = <TodayPanel timer={focusTimer} timers={timers} weather={weather} todoVersion={todoVersion} onHold={onTodoHold} />
  } else if (expanded && tab === 'Inbox') {
    body = (
      <InboxPanel
        items={inbox}
        onOpen={(it) => {
          if (it.id !== undefined) void window.overlay.noteOpen(it.id)
          setInbox((l) => l.filter((x) => x.key !== it.key))
        }}
        onDismiss={(it) => {
          if (it.id !== undefined) void window.overlay.noteDismiss(it.id)
          setInbox((l) => l.filter((x) => x.key !== it.key))
        }}
        onClearApp={(app) => {
          for (const it of inbox) if (it.app === app && it.id !== undefined) void window.overlay.noteDismiss(it.id)
          setInbox((l) => l.filter((x) => x.app !== app))
        }}
        onClear={() => {
          for (const it of inbox) if (it.id !== undefined) void window.overlay.noteDismiss(it.id)
          setInbox([])
        }}
      />
    )
  } else if (expanded && tab === 'Notes') {
    body = <NotesPanel onHold={onTodoHold} />
  } else if (expanded && tab === 'Power') {
    body = (
      <PowerPanel
        request={powerRequest}
        onRequestHandled={() => setPowerRequest(null)}
        onConfirming={onConfirming}
        onDone={onPowerDone}
      />
    )
  } else if (expanded && tab === 'Settings') {
    body = <SettingsPanel onSettings={onSettingsSaved} onHold={onTodoHold} onShowWelcome={startWelcome} onShowTour={startTour} liveHotkey={activeHotkey} />
  } else if (expanded && tab === 'System') {
    // StatsPanel exists only while visible, so its polling stops when the notch collapses or the tab changes.
    body = <StatsPanel />
  } else if (expanded && tab === 'Shinji') {
    // ShinjiPanel exists only while visible, so its polling of the Shinji OS console stops when the notch collapses.
    body = <ShinjiPanel />
  } else if (expanded && tab === 'Controls') {
    body = (
      <QuickPanel
        battery={battery}
        dndOn={dndOn}
        dndUntil={dndUntil}
        onDnd={setDnd}
        recording={recording}
        onRecord={() => (recording ? recorder.stop() : void recorder.start())}
        onShot={() => void takeShot()}
        onOpen={selectTab}
        onNotice={pushToast}
      />
    )
  } else {
    body = <div className="body body-center">{tr(tab)}</div>
  }

  return (
    <motion.div
      ref={notchRef}
      className={clickMode && !expanded ? 'notch clickable' : 'notch'}
      initial={false}
      onMouseDown={onMiddleClick}
      onClick={() => {
        // A click on a notification toast opens Gabay too: hovering one only shows its buttons, so with notifications
        // arriving back to back there was no way to open the panel.
        if (isOpen.current || !(openOnClick.current || toastNoteRef.current)) return
        if (toastNoteRef.current) {
          window.clearTimeout(toastTimer.current)
          window.clearTimeout(toastTimerRef.current)
          toastHoverRef.current = false
          toastNoteRef.current = false
          showing.current = false
          setToast(null)
        }
        overClosed.current = false
        pointerInside.current = true
        evaluate()
      }}
      animate={{
        width: size.width,
        height: size.height,
        // Auto-hide parks the collapsed notch just above the screen; it slides in when revealed or expanded.
        y: expanded || revealed || showToast || shown ? 0 : -(NOTCH.collapsed.height + 4),
        // Always flush with the top edge (the concave shoulders are drawn in CSS); only the bottom corners animate.
        borderBottomLeftRadius: bottomRadius,
        borderBottomRightRadius: bottomRadius
      }}
      transition={SPRING}
    >
      {/* The clip layer keeps content inside the animated shape while .notch itself stays unclipped for its shoulders. */}
      <div className="notch-clip">
        {/* Fixed-width panel so it never reflows mid-animation. */}
        <motion.div
          ref={panelRef}
          className="panel"
          initial={false}
          animate={{ opacity: expanded ? 1 : 0 }}
          transition={{ duration: expanded ? 0.2 : 0.1, delay: expanded ? 0.12 : 0 }}
          style={{ pointerEvents: expanded ? 'auto' : 'none', maxHeight: panelCap }}
        >
          {!welcome && !tour && (
          <div className="tabs" role="tablist" aria-label={tr('Sections')} onWheel={onTabsWheel}>
            {barTabs.map((t, i) => (
              <button
                key={t}
                role="tab"
                aria-selected={t === barTab(tab)}
                title={`${tr(t)} (Ctrl+${i + 1})`}
                aria-label={t === 'Inbox' && unseen > 0 && tab !== 'Inbox' ? `${tr(t)}, ${tr('New')}` : TAB_ICONS[t] ? tr(t) : undefined}
                className={['tab', t === barTab(tab) && 'on', TAB_ICONS[t] && 'tab-icon', t === 'Launch' && 'tab-icons-start'].filter(Boolean).join(' ')}
                tabIndex={expanded ? 0 : -1}
                onClick={() => selectTab(t)}
              >
                {TAB_ICONS[t] ? <Icon name={TAB_ICONS[t]} size={16} /> : tr(t)}
                {t === 'Inbox' && unseen > 0 && tab !== 'Inbox' && <span className="tab-badge" aria-hidden="true" />}
                {/* One marker shared by all tabs: Motion slides it from the old tab to the new one. */}
                {t === barTab(tab) && <motion.span layoutId="tab-marker" className="tab-marker" transition={SPRING} />}
              </button>
            ))}
            <AnimatePresence>
              {hud !== null && (
                <motion.div
                  className="vol-hud"
                  initial={{ opacity: 0, y: -4, scale: 0.96 }}
                  animate={{ opacity: 1, y: 0, scale: 1 }}
                  exit={{ opacity: 0, y: -4, scale: 0.96 }}
                  transition={{ duration: 0.16 }}
                >
                  <Icon name={hud === 0 ? 'volume-x' : hud < 50 ? 'volume-1' : 'volume-2'} size={14} />
                  <span className="vol-hud-bar">
                    <span style={{ transform: `scaleX(${hud / 100})` }} />
                  </span>
                  <span className="vol-hud-val">{hud}</span>
                </motion.div>
              )}
            </AnimatePresence>
          </div>
          )}
          <AnimatePresence mode="wait" initial={false}>
            <motion.div
              key={welcome ? 'welcome' : tour ? 'tour' : showResults ? 'results' : tab}
              className="body-wrap"
              initial={{ opacity: 0, y: 6 }}
              animate={{ opacity: 1, y: 0 }}
              exit={{ opacity: 0, y: -4 }}
              transition={{ duration: 0.14, ease: [0.22, 1, 0.36, 1] }}
            >
              <Suspense fallback={<Skeleton kind={TAB_SKELETON[tab] ?? 'list'} />}>{body}</Suspense>
            </motion.div>
          </AnimatePresence>
          {dockShown && <Dock apps={wins} tray={tray} unseen={unseen} onInbox={() => selectTab('Inbox')} onHold={(h) => { hold('menu', h); if (!h) evaluate() }} />}
          {hasBar && (
          <label className={parsed ? 'bar is-command' : 'bar'}>
            <Icon name={parsed ? 'command' : 'search'} size={16} />
            <input
              ref={inputRef}
              placeholder={tab === 'Clipboard' ? tr('Search clipboard') : tr('Search apps, or type a command')}
              aria-label={tr('Search or command')}
              role={tab === 'Launch' ? 'combobox' : undefined}
              aria-autocomplete={tab === 'Launch' ? 'list' : undefined}
              aria-expanded={tab === 'Launch' ? showResults && items.length > 0 : undefined}
              aria-controls={tab === 'Launch' && showResults && items.length > 0 ? 'launch-results' : undefined}
              aria-activedescendant={tab === 'Launch' && showResults && items[selected] ? `launch-opt-${selected}` : undefined}
              spellCheck={false}
              autoComplete="off"
              value={input}
              tabIndex={expanded ? 0 : -1}
              onChange={(e) => setInput(e.target.value)}
              onKeyDown={onInputKey}
              onFocus={() => {
                hold('input', true)
                setBarFocused(true)
                evaluate()
              }}
              onBlur={() => {
                hold('input', false)
                setBarFocused(false)
                evaluate()
              }}
            />
            {parsed ? (
              <span className="bar-hint on">{parsed.hint} · Enter</span>
            ) : (
              !input && barFocused && <span className="bar-hint">{tr('lock · focus 25 · todo … · open …')}</span>
            )}
          </label>
          )}
        </motion.div>

        {/* Collapsed pill content: clock, or the focus-timer ring while one exists. */}
        <motion.div
          className="status"
          initial={false}
          animate={{ opacity: expanded || showToast ? 0 : 1 }}
          transition={{ duration: 0.12 }}
        >
          <NotchStatus
            clock={clock}
            timer={focusTimer}
            battery={battery}
            wired={!hasWifi}
            net={net}
            media={live ? media : null}
            weather={weather}
            minimal={dndOn}
            privacy={privacy}
            attention={attention}
            recordingMs={recording ? Date.now() - (recorder.startedAt ?? Date.now()) : null}
            stopwatchMs={timers.stopwatch.running ? timers.elapsedMs : null}
            countdown={soonest ? { leftMs: leftOf(soonest, timers.now), totalMs: soonest.totalMs } : null}
            download={live ? download : null}
            update={live ? updating : null}
            shinji={shinjiHexes}
          />
        </motion.div>
        <AnimatePresence>{showToast && toast && (
            <NotchToast
              key={toast.id}
              toast={toast}
              actions={
                toast.noteId !== undefined
                  ? {
                      onDismiss: () => {
                        void window.overlay.noteDismiss(toast.noteId as number)
                        showNext()
                      },
                      onOpen: () => {
                        void window.overlay.noteOpen(toast.noteId as number)
                        showNext()
                      }
                    }
                  : undefined
              }
            />
          )}</AnimatePresence>
      </div>
    </motion.div>
  )
}
