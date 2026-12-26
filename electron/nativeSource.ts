// C# source of Gabay's native helper. Compiled once on the user's PC with the C# compiler that ships with Windows
// (.NET Framework 4.x), against the Windows Runtime metadata in System32\WinMetadata, and cached in userData/bin.
// Keep it free of backticks and "${" (it lives in a template literal).
//
// Protocol, one line each way:
//   pushes   fs 0 | fs 1 L T R B        full screen on some monitor (physical pixels)
//            media <json|null>          now playing, on change (art only when the track changes)
//            note <json>                a new Windows notification (only while notes are on)
//            notedismiss <id> | noteopen <id>   remove a notification from Windows, or open the app it came from
//            noteaccess <status>        whether Windows lets Gabay read notifications (Allowed, Denied, ...)
//   requests <id> <command> [args]  ->  r <id> <json>
//            vol <0-100> | volget | micget | micset mute|unmute | media toggle|next|prev | bt | notes on|off
//            appbar L T R B H [notch][;...] | appbar off   (reserve a band at the top of each monitor given, physical pixels; it
//                                             sits right under the notch window, given as a number)
//            ownfocus <hwnd>                 (bring one of Gabay's own windows to the front with the keyboard focus: the
//                                             foreground handoff Electron can't get from a key the helper saw)
//            toolwin <hwnd>                  (hide one of Gabay's own windows from Alt+Tab)
//            clipok                          (false when the copying app asked to keep it out of clipboard history)
//            clipseq                         (clipboard sequence number: changes on every copy)
//            mixer | appvol <pid> <0-100>    (per-app volume)
//            seek <seconds>                  (now playing)
//            wins on|off | windows           (open windows: pushed on change while on, or asked for)
//            cover L T R B | cover off       (watch a strip of the screen, physical pixels: pushes cover 1 while a window
//                                             of another app is under it, cover 0 when none is)
//            focus <h> | minimize <h>        (switch to / minimize an open window)
//            paste                           (Ctrl+V into the window under Gabay in the z-order, or the foreground one; only on a click)
//            tbget | tbset <0|1> [restore]   (the Windows taskbar's auto-hide; restore is applied when Gabay exits)
//            tray on <gabay pid> | tray off | trayclick <id> l|r   (Gabay as the notification area)
//            traywait <id> <grace ms>        (after a right-click: true while that app's menu is still open, checked
//                                             for up to 6 s; false once it closed, or if none opened within the grace)
//            tbhide <0|1>                    (hide the taskbar windows outright; always shown again when Gabay exits)
//            startmenu                       (open or close the Start menu, as the taskbar's Start button does)
//            winkey <0|1>                    (1: a plain tap of the Windows key does not open Start but pushes "winkey";
//                                             Win plus any other key, and a held Win, are left alone)
//            desktop                         (Show desktop and back, as the taskbar's far corner does)
//            files <base64 utf-8 query>      (up to 8 files and folders in the user's folders whose names match, from
//                                             Windows' search index, newest first: [{p,n}])
//            taskview                       (open Task view: presses Win+Tab, only when the dock button is clicked)
//            appicon <base64 utf-8 path>     (the picture the shell shows for a file or a shell:AppsFolder item, as a
//                                             base64 PNG string, or null)
//   pushes   priv <json>                     camera / microphone in use, and by which apps
//            wins <json>                     open windows, in z-order, while wins is on
//            winkey                          a plain Windows key tap was swallowed (only while winkey is on)
//            cover 0 | cover 1               smart hide: a window is under the notch strip (only while cover is on)
//            tray <json>                     tray icons, while tray is on
//            start 0|1                       the Start menu (or its search) is in front
export const NATIVE_SOURCE = String.raw`
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using System.Windows.Forms;
using Microsoft.Win32;
using Windows.Foundation;
using Windows.Media.Control;
using Windows.Storage.Streams;
using Windows.UI.Notifications;
using Windows.UI.Notifications.Management;
using Windows.Devices.Enumeration;
using Windows.Devices.Bluetooth;

[Guid("5CDF2C82-841E-4546-9722-0CF74078229A"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IAudioEndpointVolume {
  int f(); int g(); int h(); int i();
  int SetMasterVolumeLevelScalar(float fLevel, Guid pguidEventContext);
  int j();
  int GetMasterVolumeLevelScalar(out float pfLevel);
  int k(); int l(); int m(); int n();
  int SetMute([MarshalAs(UnmanagedType.Bool)] bool bMute, Guid pguidEventContext);
  int GetMute(out bool pbMute);
}
[Guid("D666063F-1587-4E43-81F1-B948E807363F"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IMMDevice { int Activate(ref Guid id, int clsCtx, int activationParams, out IAudioEndpointVolume aev); }
[Guid("A95664D2-9614-4F35-A746-DE8DB63617E6"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IMMDeviceEnumerator { int f(); int GetDefaultAudioEndpoint(int dataFlow, int role, out IMMDevice endpoint); }
[ComImport, Guid("BCDE0395-E52F-467C-8E3D-C4579291692E")] class MMDeviceEnumeratorComObject { }

// Per-app volume: the same audio sessions the Windows volume mixer lists.
[ComImport, Guid("D666063F-1587-4E43-81F1-B948E807363F"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IMMDeviceAny { void Activate(ref Guid id, int clsCtx, IntPtr activationParams, [MarshalAs(UnmanagedType.IUnknown)] out object o); }
[ComImport, Guid("A95664D2-9614-4F35-A746-DE8DB63617E6"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IMMDeviceEnumeratorAny {
  void EnumAudioEndpoints(int dataFlow, int stateMask, out IMMDeviceCollection devices);
  void GetDefaultAudioEndpoint(int dataFlow, int role, out IMMDeviceAny endpoint);
}
// Sound output: the playback devices Windows lists, and which one is the default.
[ComImport, Guid("D666063F-1587-4E43-81F1-B948E807363F"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IMMDeviceFull {
  void Activate(ref Guid id, int clsCtx, IntPtr activationParams, [MarshalAs(UnmanagedType.IUnknown)] out object o);
  void OpenPropertyStore(int access, out IPropertyStore store);
  void GetId([MarshalAs(UnmanagedType.LPWStr)] out string id);
}
[ComImport, Guid("886d8eeb-8cf2-4446-8d02-cdba1dbdcf99"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IPropertyStore {
  void GetCount(out uint n); void GetAt(uint i, out PROPKEY k);
  void GetValue(ref PROPKEY k, out PROPVAR v);
}
[StructLayout(LayoutKind.Sequential)] struct PROPKEY { public Guid fmtid; public uint pid; }
[StructLayout(LayoutKind.Sequential)] struct PROPVAR { public ushort vt, r1, r2, r3; public IntPtr p; public IntPtr q; }
[ComImport, Guid("f8679f50-850a-41cf-9c72-430f290290c8"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IPolicyConfig {
  void a(); void b(); void c(); void d(); void e(); void f(); void g(); void h(); void i(); void j();
  void SetDefaultEndpoint([MarshalAs(UnmanagedType.LPWStr)] string id, int role);
}
[ComImport, Guid("870af99c-171d-4f9e-af0d-e63df40c2bc9")] class PolicyConfigComObject { }
[ComImport, Guid("0BD7A1BE-7A1A-44DB-8397-CC5392387B5E"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IMMDeviceCollection { void GetCount(out uint n); void Item(uint i, out IMMDeviceAny device); }
[ComImport, Guid("77AA99A0-1BD6-484F-8BC7-2C654C9A9B6F"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IAudioSessionManager2 { void a(); void b(); void GetSessionEnumerator(out IAudioSessionEnumerator e); }
[ComImport, Guid("E2F5BB11-0570-40CA-ACDD-3AA01277DEE8"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IAudioSessionEnumerator { void GetCount(out int n); void GetSession(int i, out IAudioSessionControl2 s); }
[ComImport, Guid("bfb7ff88-7239-4fc9-8fa2-07c950be9c6d"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IAudioSessionControl2 {
  void GetState(out int state);
  void GetDisplayName([MarshalAs(UnmanagedType.LPWStr)] out string name);
  void c(); void d(); void e(); void f(); void g(); void h(); void i();
  void GetSessionIdentifier([MarshalAs(UnmanagedType.LPWStr)] out string id);
  void GetSessionInstanceIdentifier([MarshalAs(UnmanagedType.LPWStr)] out string id);
  void GetProcessId(out uint pid);
  [PreserveSig] int IsSystemSoundsSession();
}
// Sessions here refuse ISimpleAudioVolume (E_NOINTERFACE on this Windows build) but take the per-channel one, so the
// app's level is set on every channel and read as the loudest.
[ComImport, Guid("1C158861-B533-4B30-B1CF-E853E51C59B8"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IChannelAudioVolume {
  void GetChannelCount(out uint n);
  void SetChannelVolume(uint i, float level, ref Guid ctx);
  void GetChannelVolume(uint i, out float level);
}

// Camera in use: Media Foundation's sensor activity monitor reports which processes are streaming from each camera.
// (Windows stopped keeping the privacy record in the registry up to date, so this is the live source.)
[ComImport, Guid("DE5072EE-DBE3-46DC-8A87-B6F631194751"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IMFSensorActivitiesReportCallback { [PreserveSig] int OnActivitiesReport(IMFSensorActivitiesReport report); }
[ComImport, Guid("683F7A5E-4A19-43CD-B1A9-DBF4AB3F7777"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IMFSensorActivitiesReport { void GetCount(out uint n); void GetActivityReport(uint i, out IMFSensorActivityReport r); }
[ComImport, Guid("3E8C4BE1-A8C2-4528-90DE-2851BDE5FEAD"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IMFSensorActivityReport {
  void GetFriendlyName(IntPtr buf, uint cch, out uint written);
  void GetSymbolicLink(IntPtr buf, uint cch, out uint written);
  void GetProcessCount(out uint n);
  void GetProcessActivity(uint i, out IMFSensorProcessActivity a);
}
[ComImport, Guid("39DC7F4A-B141-4719-813C-A7F46162A2B8"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IMFSensorProcessActivity { void GetProcessId(out uint pid); void GetStreamingState([MarshalAs(UnmanagedType.Bool)] out bool on); }
[ComImport, Guid("D0CEF145-B3F4-4340-A2E5-7A5080CA05CB"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IMFSensorActivityMonitor { void Start(); void Stop(); }

[ComVisible(true), ClassInterface(ClassInterfaceType.None)]
class CameraWatch : IMFSensorActivitiesReportCallback {
  public volatile uint[] Streaming = new uint[0];
  public Action Changed;
  public int OnActivitiesReport(IMFSensorActivitiesReport report) {
    try {
      var pids = new List<uint>();
      uint n; report.GetCount(out n);
      for (uint i = 0; i < n; i++) {
        IMFSensorActivityReport r; report.GetActivityReport(i, out r);
        uint pc; r.GetProcessCount(out pc);
        for (uint j = 0; j < pc; j++) {
          IMFSensorProcessActivity a; r.GetProcessActivity(j, out a);
          bool on; a.GetStreamingState(out on);
          uint pid; a.GetProcessId(out pid);
          if (on && !pids.Contains(pid)) pids.Add(pid);
        }
      }
      Streaming = pids.ToArray();
      if (Changed != null) Changed();
    } catch { }
    return 0;
  }
}

// Windows that were already open when the band arrived. Windows fits new and maximized windows below an app bar, but a
// window that is already snapped or placed at the top of the screen stays where it is, with its top under the band. So
// those move down to start below the band, keeping their bottom edge; and when the band goes, windows that start
// exactly where it ended move back up. Only proper app windows on the band's screen whose top is at the very top of
// it: nothing dragged above the screen, nothing full screen or always on top, no tool windows, dialogs or Gabay's own.
static class TopFit {
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
  delegate bool EnumFn(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] static extern bool EnumWindows(EnumFn f, IntPtr l);
  [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] static extern bool IsIconic(IntPtr h);
  [DllImport("user32.dll")] static extern bool IsZoomed(IntPtr h);
  [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] static extern IntPtr GetWindow(IntPtr h, uint cmd);
  [DllImport("user32.dll")] static extern int GetWindowLong(IntPtr h, int i);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")] static extern IntPtr MonitorFromWindow(IntPtr h, uint flags);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassName(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int w, int hh, uint flags);
  [DllImport("dwmapi.dll")] static extern int DwmGetWindowAttribute(IntPtr h, int attr, out RECT r, int size);
  [DllImport("dwmapi.dll")] static extern int DwmGetWindowAttribute(IntPtr h, int attr, out int v, int size);
  // no z-order change, no activation, and asynchronous so a hung app can't hold the band up
  const uint FLAGS = 0x0004 | 0x0010 | 0x0200 | 0x4000;
  const int ROOM = 120; // a window must reach at least this far below the band's edge to be moved (physical pixels)

  /** An app window on the monitor: visible, not minimized, top-level and unowned, not tool or topmost, not cloaked. */
  static bool Eligible(IntPtr h, IntPtr hmon, uint skip1, uint skip2, uint only) {
    try {
      if (!IsWindowVisible(h) || IsIconic(h) || GetWindow(h, 4) != IntPtr.Zero) return false; // GW_OWNER: dialogs go with their owner
      int ex = GetWindowLong(h, -20), st = GetWindowLong(h, -16);
      if ((st & 0x40000000) != 0) return false; // WS_CHILD: part of another window
      if ((ex & (0x8 | 0x80 | 0x08000000)) != 0) return false; // topmost, tool window, no-activate (overlays)
      if ((st & 0x00C00000) != 0x00C00000 && (st & 0x00040000) == 0) return false; // neither a title bar nor a sizing border
      int cloaked; if (DwmGetWindowAttribute(h, 14, out cloaked, 4) == 0 && cloaked != 0) return false; // on another desktop
      uint pid; GetWindowThreadProcessId(h, out pid);
      if (pid == skip1 || pid == skip2 || (only != 0 && pid != only)) return false;
      if (MonitorFromWindow(h, 0) != hmon) return false; // MONITOR_DEFAULTTONULL: mostly on another screen
      var cls = new StringBuilder(64); GetClassName(h, cls, 64);
      var c = cls.ToString();
      return c != "Progman" && c != "WorkerW" && c != "Shell_TrayWnd" && c != "Shell_SecondaryTrayWnd";
    } catch { return false; }
  }

  static List<IntPtr> Windows(IntPtr hmon, uint skip1, uint skip2, uint only) {
    var list = new List<IntPtr>();
    EnumFn fn = (h, l) => { if (Eligible(h, hmon, skip1, skip2, only)) list.Add(h); return true; };
    EnumWindows(fn, IntPtr.Zero);
    GC.KeepAlive(fn);
    return list;
  }

  /** The window's visible frame (without the invisible resize borders), and its full rect. */
  static void Rects(IntPtr h, out RECT win, out RECT frame) {
    GetWindowRect(h, out win);
    if (DwmGetWindowAttribute(h, 9, out frame, Marshal.SizeOf(typeof(RECT))) != 0) frame = win; // DWMWA_EXTENDED_FRAME_BOUNDS
  }

  static bool FullScreen(RECT f, RECT mon) { return f.L <= mon.L && f.T <= mon.T && f.R >= mon.R && f.B >= mon.B; }

  /** Moves the top edge of a window to y, keeping its bottom edge. */
  static void TopTo(IntPtr h, RECT win, RECT frame, int y) {
    int dy = y - frame.T;
    SetWindowPos(h, IntPtr.Zero, win.L, win.T + dy, win.R - win.L, (win.B - win.T) - dy, FLAGS);
  }

  /** One window: if its top is under the band (and it isn't full screen or mostly inside the band), it starts below it. */
  static bool DownOne(IntPtr h, RECT mon, int bandBottom) {
    RECT win, frame; Rects(h, out win, out frame);
    // A maximized window covers the whole screen when the taskbar auto-hides; that is not a full-screen app (those drop
    // their title bar and frame, so they never get this far).
    if (!IsZoomed(h) && FullScreen(frame, mon)) return false;
    if (frame.T < mon.T - 2 || frame.T >= bandBottom || frame.B < bandBottom + ROOM) return false;
    TopTo(h, win, frame, bandBottom);
    return true;
  }

  /** The band now takes the monitor's top down to bandBottom: windows whose top is under it start below it. */
  public static int Down(IntPtr hmon, RECT mon, int bandBottom, uint skip1, uint skip2, uint only) {
    int n = 0;
    foreach (var h in Windows(hmon, skip1, skip2, only)) if (DownOne(h, mon, bandBottom)) n++;
    return n;
  }

  /** A window that just appeared or came back from minimized: the same, for that window alone. */
  public static bool Arrived(IntPtr h, IntPtr hmon, RECT mon, int bandBottom, uint skip1, uint skip2, uint only) {
    return Eligible(h, hmon, skip1, skip2, only) && DownOne(h, mon, bandBottom);
  }

  /** The band that ended at bandBottom has gone: windows that start exactly there go back up to the usable top. */
  public static int Up(IntPtr hmon, RECT mon, int bandBottom, int workTop, uint skip1, uint skip2, uint only) {
    if (workTop >= bandBottom) return 0; // the space hasn't come back (yet)
    int n = 0;
    foreach (var h in Windows(hmon, skip1, skip2, only)) {
      RECT win, frame; Rects(h, out win, out frame);
      if (Math.Abs(frame.T - bandBottom) > 1 || frame.B < bandBottom + ROOM) continue;
      TopTo(h, win, frame, workTop);
      n++;
    }
    return n;
  }
}

// The reserved band: a black, never-activated strip registered as an app bar, so Windows fits maximized and snapped
// windows below it (the same mechanism the taskbar uses). It sits just under Gabay's notch (never over it, or it
// hides the clock) and steps aside while an app is full screen.
// On some PCs Explorer keeps the band registered but its usable-area figure comes back as the whole screen, or it
// isn't worked out again when the band goes. So the band checks the figure and puts it right, only ever by its own
// height, and stops if something else keeps changing it.
class Band : Form {
  [StructLayout(LayoutKind.Sequential)] struct RECT { public int L, T, R, B; }
  [StructLayout(LayoutKind.Sequential)] struct MONITORINFO { public int cbSize; public RECT rcMonitor; public RECT rcWork; public uint dwFlags; }
  [StructLayout(LayoutKind.Sequential)] struct APPBARDATA { public int cbSize; public IntPtr hWnd; public uint uCallbackMessage; public uint uEdge; public RECT rc; public IntPtr lParam; }
  [DllImport("shell32.dll")] static extern UIntPtr SHAppBarMessage(uint msg, ref APPBARDATA d);
  [DllImport("user32.dll")] static extern uint RegisterWindowMessage(string s);
  [DllImport("user32.dll")] static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int w, int hh, uint flags);
  [DllImport("user32.dll")] static extern IntPtr MonitorFromRect(ref RECT r, uint flags);
  [DllImport("user32.dll")] static extern bool GetMonitorInfo(IntPtr m, ref MONITORINFO mi);
  [DllImport("user32.dll")] static extern bool SystemParametersInfo(uint a, uint b, ref RECT r, uint f);
  [DllImport("user32.dll")] static extern bool IsWindow(IntPtr h);
  [DllImport("user32.dll")] static extern int GetWindowLong(IntPtr h, int i);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")] static extern IntPtr GetWindow(IntPtr h, uint cmd);
  const uint ABM_NEW = 0, ABM_REMOVE = 1, ABM_QUERYPOS = 2, ABM_SETPOS = 3, ABE_TOP = 1;
  const int ABN_POSCHANGED = 1, ABN_FULLSCREENAPP = 2;
  const int WM_SETTINGCHANGE = 0x001A, SPI_SETWORKAREA = 0x002F;
  const uint NOMOVE_NOSIZE_NOACTIVATE = 0x0002 | 0x0001 | 0x0010;
  static readonly IntPtr TOPMOST = new IntPtr(-1), BOTTOM = new IntPtr(1);
  readonly uint callback = RegisterWindowMessage("GabayAppBar");
  readonly uint taskbarCreated = RegisterWindowMessage("TaskbarCreated");
  readonly uint owner;    // Gabay's process: the band only ever goes under a window of Gabay's own
  readonly bool physical; // this thread works in physical pixels, so the checks compare like with like
  readonly System.Windows.Forms.Timer check = new System.Windows.Forms.Timer();
  readonly System.Windows.Forms.Timer soon = new System.Windows.Forms.Timer();
  bool registered, behind;
  int l, t, r, b, h;
  IntPtr above;
  RECT placed;       // where Explorer put the band
  int strikes;       // usable-area fixes undone again within seconds
  DateTime lastFix;
  int pauses;                     // times the band has stepped back from a fight over the usable area
  DateTime pauseUntil = DateTime.MinValue;
  static readonly uint me = (uint)Process.GetCurrentProcess().Id;
  // Windows that appear (or come back from minimized) while the band is there: fitted below it once they settle.
  delegate void WinEventFn(IntPtr hook, uint ev, IntPtr h, int obj, int child, uint thread, uint time);
  [DllImport("user32.dll")] static extern IntPtr SetWinEventHook(uint min, uint max, IntPtr mod, WinEventFn fn, uint pid, uint tid, uint flags);
  [DllImport("user32.dll")] static extern bool UnhookWinEvent(IntPtr hook);
  WinEventFn onEvent; // kept alive: Windows calls it
  IntPtr hookShow, hookRestore;
  readonly System.Windows.Forms.Timer arrive = new System.Windows.Forms.Timer();
  readonly List<IntPtr> arrived = new List<IntPtr>();

  public Band(uint owner, bool physical) {
    this.owner = owner;
    this.physical = physical;
    FormBorderStyle = FormBorderStyle.None;
    ShowInTaskbar = false;
    // Clear: the strip only reserves room (the app bar), it paints nothing, so the desktop shows through and the notch
    // looks like it floats. Black is the transparency key, which also lets clicks fall through to the desktop.
    BackColor = System.Drawing.Color.Black;
    TransparencyKey = System.Drawing.Color.Black;
    StartPosition = FormStartPosition.Manual;
    TopMost = true;
    check.Interval = 2000;
    check.Tick += (s, e) => Check();
    soon.Interval = 300;
    soon.Tick += (s, e) => { soon.Stop(); Check(); Fit(); };
    arrive.Interval = 350;
    arrive.Tick += (s, e) => { arrive.Stop(); FitArrived(); };
  }

  static TopFit.RECT R(RECT r) { var x = new TopFit.RECT(); x.L = r.L; x.T = r.T; x.R = r.R; x.B = r.B; return x; }

  // Windows already open whose top is under the band start below it instead (see TopFit).
  void Fit() {
    if (!registered || !physical) return;
    TopFit.Down(Monitor(placed), R(Mon().rcMonitor), placed.B, owner, me, 0);
  }

  // The band has gone from where it was: windows that started right below it go back up to the top. Only if that screen
  // is still attached (MONITOR_DEFAULTTONULL), so a screen unplugged meanwhile never moves windows on another one.
  void Unfit(RECT was) {
    if (!physical) return;
    var hmon = MonitorFromRect(ref was, 0);
    if (hmon == IntPtr.Zero) return;
    var mi = new MONITORINFO(); mi.cbSize = Marshal.SizeOf(typeof(MONITORINFO));
    if (!GetMonitorInfo(hmon, ref mi)) return;
    TopFit.Up(hmon, R(mi.rcMonitor), was.B, mi.rcWork.T, owner, me, 0);
  }
  // Screens the band has left (Follow mouse) whose windows still start below it: they go back up when it is turned off.
  readonly List<RECT> left = new List<RECT>();

  void Watch(bool on) {
    if (on && hookShow == IntPtr.Zero) {
      if (onEvent == null) onEvent = OnWinEvent;
      hookShow = SetWinEventHook(0x8002, 0x8002, IntPtr.Zero, onEvent, 0, 0, 2); // EVENT_OBJECT_SHOW; out of context, not this process
      hookRestore = SetWinEventHook(0x0017, 0x0017, IntPtr.Zero, onEvent, 0, 0, 2); // EVENT_SYSTEM_MINIMIZEEND
    } else if (!on && hookShow != IntPtr.Zero) {
      UnhookWinEvent(hookShow);
      if (hookRestore != IntPtr.Zero) UnhookWinEvent(hookRestore);
      hookShow = hookRestore = IntPtr.Zero;
      arrive.Stop();
      arrived.Clear();
    }
  }

  void OnWinEvent(IntPtr hook, uint ev, IntPtr h, int obj, int child, uint thread, uint time) {
    if (obj != 0 || child != 0 || h == IntPtr.Zero) return; // the window itself, not a part of it
    if ((GetWindowLong(h, -16) & 0x40000000) != 0 || (GetWindowLong(h, -20) & (0x8 | 0x80 | 0x08000000)) != 0) return; // child, topmost, tool or overlay
    if (arrived.Count < 64 && !arrived.Contains(h)) arrived.Add(h);
    if (!arrive.Enabled) arrive.Start(); // a moment for its app to put it where it goes
  }

  void FitArrived() {
    var list = arrived.ToArray();
    arrived.Clear();
    if (!registered || !physical) return;
    var hmon = Monitor(placed);
    var mon = R(Mon().rcMonitor);
    foreach (var h in list) TopFit.Arrived(h, hmon, mon, placed.B, owner, me, 0);
  }
  protected override bool ShowWithoutActivation { get { return true; } }
  protected override CreateParams CreateParams {
    get { var p = base.CreateParams; p.ExStyle |= 0x80 | 0x08000000; return p; } // WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE
  }

  APPBARDATA Data() { var d = new APPBARDATA(); d.cbSize = Marshal.SizeOf(typeof(APPBARDATA)); d.hWnd = Handle; return d; }

  // The band's app bar requests go straight to Explorer. While Gabay collects tray icons, its own Shell_TrayWnd stands in
  // front (apps find the tray by its class), and on some PCs Explorer doesn't take in a band whose requests came through
  // it; so for the moment of each request Gabay's steps behind Explorer's.
  UIntPtr Bar(uint msg, ref APPBARDATA d) {
    bool aside = Native.TrayAside();
    Native.bandHwnd = d.hWnd; // the band making this request (there is one per screen)
    UIntPtr r;
    try { r = SHAppBarMessage(msg, ref d); } finally { if (aside) Native.TrayBack(); }
    return r;
  }

  // Each new registration gets a window Explorer has never seen: on some PCs it won't take back a band window it was
  // told to remove (the band then stays out of the usable area however often it is registered again).
  bool used;
  void Fresh() { if (used) RecreateHandle(); used = true; }

  public bool Is(int l, int t) { return registered && this.l == l && this.t == t; }
  public bool Active { get { return registered; } }

  public void Reserve(int l, int t, int r, int b, int h, IntPtr notch) {
    bool changed = !registered || l != this.l || t != this.t || r != this.r || b != this.b || h != this.h;
    this.l = l; this.t = t; this.r = r; this.b = b; this.h = h;
    uint pid = 0;
    above = notch != IntPtr.Zero && owner != 0 && IsWindow(notch) && GetWindowThreadProcessId(notch, out pid) != 0 && pid == owner ? notch : IntPtr.Zero;
    if (changed) { strikes = 0; pauses = 0; pauseUntil = DateTime.MinValue; }
    bool had = registered;
    var before = placed;
    if (!registered) { Fresh(); var d = Data(); d.uCallbackMessage = callback; Bar(ABM_NEW, ref d); registered = true; }
    // Nothing new to tell Explorer otherwise: asking again only has it work the usable area out again, which on some PCs
    // leaves the band out.
    if (changed) Place();
    // moved to another screen (Follow mouse): that screen gets its space back if Explorer kept it. Its windows stay where
    // they are: the band follows the pointer from screen to screen, and moving them each time would resize them over and
    // over. They go back up when the band is turned off.
    if (had && physical && Monitor(before) != Monitor(placed)) {
      GiveBack(before);
      var gone = Monitor(before);
      left.RemoveAll(x => Monitor(x) == gone);
      left.Add(before);
    }
    var here = Monitor(placed);
    left.RemoveAll(x => Monitor(x) == here); // back on a screen it had left: that one is the current band again
    if (!Visible) Show();
    if (!behind) Raise();
    if (physical) { check.Start(); Check(); Watch(true); Fit(); }
  }

  void Place() {
    var d = Data();
    d.uEdge = ABE_TOP;
    d.rc.L = l; d.rc.R = r; d.rc.T = t; d.rc.B = t + h;
    Bar(ABM_QUERYPOS, ref d); // Windows may move it below another top bar
    d.rc.B = d.rc.T + h;
    Bar(ABM_SETPOS, ref d);
    placed = d.rc;
    SetWindowPos(Handle, IntPtr.Zero, d.rc.L, d.rc.T, d.rc.R - d.rc.L, h, 0x0004 | 0x0010 | 0x0040); // no z-order change, no activate, show
  }

  // Gabay's notch, while it is a topmost window; the band goes right under it.
  IntPtr NotchWindow() { return above != IntPtr.Zero && IsWindow(above) && (GetWindowLong(above, -20) & 0x8) != 0 ? above : IntPtr.Zero; }

  void Raise() {
    if ((GetWindowLong(Handle, -20) & 0x8) == 0) SetWindowPos(Handle, TOPMOST, 0, 0, 0, 0, NOMOVE_NOSIZE_NOACTIVATE); // back from behind a full-screen app
    var a = NotchWindow();
    if (a != IntPtr.Zero) SetWindowPos(Handle, a, 0, 0, 0, 0, NOMOVE_NOSIZE_NOACTIVATE);
  }

  bool UnderNotch() {
    var a = NotchWindow();
    if (a == IntPtr.Zero) return true;
    var w = Handle;
    for (int i = 0; i < 512 && (w = GetWindow(w, 3)) != IntPtr.Zero; i++) if (w == a) return true; // GW_HWNDPREV: the windows above
    return false;
  }

  static IntPtr Monitor(RECT rc) { return MonitorFromRect(ref rc, 2); } // MONITOR_DEFAULTTONEAREST
  static MONITORINFO Mon(RECT rc) {
    var mi = new MONITORINFO(); mi.cbSize = Marshal.SizeOf(typeof(MONITORINFO));
    GetMonitorInfo(Monitor(rc), ref mi);
    return mi;
  }
  MONITORINFO Mon() { return Mon(placed); }

  // The band has left where it was: if Explorer still keeps exactly its space there, give back exactly that.
  static void GiveBack(RECT was) {
    var hmon = MonitorFromRect(ref was, 0); // MONITOR_DEFAULTTONULL: another screen's own band must not be undone
    if (hmon == IntPtr.Zero) return;
    var mi = new MONITORINFO(); mi.cbSize = Marshal.SizeOf(typeof(MONITORINFO));
    if (!GetMonitorInfo(hmon, ref mi)) return;
    if (mi.rcWork.T == was.B && was.T >= mi.rcMonitor.T) { var w = mi.rcWork; w.T = was.T; SystemParametersInfo(SPI_SETWORKAREA, 0, ref w, 2); }
  }

  void Check() {
    if (!registered || !physical) return;
    if (!behind && !UnderNotch()) Raise();
    var mi = Mon();
    var m = mi.rcMonitor;
    // only a band that lies on its monitor (a screen that just changed is placed again by Gabay first)
    if (placed.L < m.L || placed.R > m.R || placed.T < m.T || placed.B >= mi.rcWork.B) return;
    if (mi.rcWork.T >= placed.B) return; // honored
    // Something else keeps setting the usable area: leave it be for a while rather than fight, then try again, waiting
    // longer each time (30 s, 1, 2, 4, 8, then 10 minutes), until Gabay moves the band.
    if (DateTime.UtcNow < pauseUntil) return;
    if (DateTime.UtcNow - lastFix < TimeSpan.FromSeconds(15)) strikes++; else strikes = 0;
    if (strikes >= 3) {
      strikes = 0;
      pauseUntil = DateTime.UtcNow + TimeSpan.FromSeconds(Math.Min(600, 30 << Math.Min(pauses, 5)));
      pauses++;
      return;
    }
    lastFix = DateTime.UtcNow;
    // Explorer left the band out of the usable area, or lost it: register it anew, in a fresh window, which has Explorer
    // work the area out again with the band in it (a band it no longer knows makes the removal a no-op)
    var gone = Data();
    Bar(ABM_REMOVE, ref gone);
    Fresh();
    var d = Data(); d.uCallbackMessage = callback;
    Bar(ABM_NEW, ref d);
    Place();
    mi = Mon();
    if (mi.rcWork.T >= placed.B) return;
    // still left out: start the usable area under the band, the rest of it as Windows has it
    var w = mi.rcWork; w.T = placed.B;
    SystemParametersInfo(SPI_SETWORKAREA, 0, ref w, 2); // SPIF_SENDCHANGE: maximized windows refit
  }

  public void Release() {
    check.Stop();
    soon.Stop();
    Watch(false);
    if (registered) {
      // shrink to nothing first, so Explorer works the usable area out again as it does for a move, then leave
      var d = Data(); d.uEdge = ABE_TOP; d.rc = placed; d.rc.B = d.rc.T;
      Bar(ABM_SETPOS, ref d);
      var gone = Data();
      Bar(ABM_REMOVE, ref gone);
      registered = false;
      if (physical) {
        GiveBack(placed);
        Unfit(placed);
        foreach (var x in left) Unfit(x);
      }
      left.Clear();
    }
    Hide();
  }

  protected override void WndProc(ref Message m) {
    if (registered && m.Msg == (int)callback) {
      if ((int)m.WParam == ABN_POSCHANGED) Place();
      else if ((int)m.WParam == ABN_FULLSCREENAPP) {
        // Full screen app opened: drop behind it; closed: back on top, under the notch.
        behind = m.LParam != IntPtr.Zero;
        if (behind) SetWindowPos(Handle, BOTTOM, 0, 0, 0, 0, NOMOVE_NOSIZE_NOACTIVATE);
        else Raise();
      }
    } else if (registered && m.Msg == (int)taskbarCreated) {
      // Explorer started again and forgot its app bars: register anew (harmless when it still has this one)
      var d = Data(); d.uCallbackMessage = callback; Bar(ABM_NEW, ref d);
      Place();
      if (physical) { soon.Stop(); soon.Start(); }
    } else if (registered && physical && m.Msg == WM_SETTINGCHANGE && (int)m.WParam == SPI_SETWORKAREA) {
      soon.Stop(); soon.Start(); // the usable area changed: look again once things settle
    }
    base.WndProc(ref m);
  }

  protected override void OnFormClosing(FormClosingEventArgs e) { Release(); base.OnFormClosing(e); }
}

// A hidden window that Windows tells about top-level windows opening, closing, being activated or flashing for
// attention (the same "shell hook" messages the taskbar gets), so the open-apps list needs no polling.
class ShellWatch : Form {
  [DllImport("user32.dll")] static extern bool RegisterShellHookWindow(IntPtr h);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern uint RegisterWindowMessage(string s);
  readonly uint msg = RegisterWindowMessage("SHELLHOOK");
  public Action<int, IntPtr> OnShell;
  public ShellWatch() { FormBorderStyle = FormBorderStyle.None; ShowInTaskbar = false; }
  protected override CreateParams CreateParams {
    get { var p = base.CreateParams; p.ExStyle |= 0x80; return p; } // WS_EX_TOOLWINDOW
  }
  public void Watch() { RegisterShellHookWindow(Handle); }
  protected override void WndProc(ref Message m) {
    if (m.Msg == (int)msg && OnShell != null) { try { OnShell(m.WParam.ToInt32(), m.LParam); } catch { } }
    base.WndProc(ref m);
  }
}

static class Native {
  [StructLayout(LayoutKind.Sequential)] struct RECT { public int L, T, R, B; }
  [StructLayout(LayoutKind.Sequential)] struct MONITORINFO { public int cbSize; public RECT rcMonitor; public RECT rcWork; public uint dwFlags; }
  [DllImport("user32.dll")] static extern bool SetProcessDPIAware();
  [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] static extern IntPtr GetShellWindow();
  [DllImport("user32.dll")] static extern IntPtr GetDesktopWindow();
  [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] static extern int GetWindowLong(IntPtr h, int i);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")] static extern IntPtr MonitorFromWindow(IntPtr h, uint flags);
  [DllImport("user32.dll")] static extern bool GetMonitorInfo(IntPtr m, ref MONITORINFO mi);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassName(IntPtr h, StringBuilder s, int n);
  [DllImport("kernel32.dll")] static extern IntPtr OpenProcess(uint access, bool inherit, uint pid);
  [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
  [DllImport("kernel32.dll", CharSet = CharSet.Unicode)] static extern bool QueryFullProcessImageName(IntPtr h, int flags, StringBuilder s, ref int size);
  delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] static extern bool IsWindow(IntPtr h);
  [DllImport("user32.dll")] static extern bool IsIconic(IntPtr h);
  [DllImport("user32.dll")] static extern IntPtr GetWindow(IntPtr h, uint cmd);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] static extern int GetWindowTextLength(IntPtr h);
  [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc f, IntPtr l);
  [DllImport("user32.dll")] static extern bool EnumChildWindows(IntPtr p, EnumProc f, IntPtr l);
  [DllImport("user32.dll")] static extern bool ShowWindow(IntPtr h, int cmd);
  [DllImport("user32.dll")] static extern bool ShowWindowAsync(IntPtr h, int cmd);
  [DllImport("user32.dll")] static extern bool PostMessage(IntPtr h, uint msg, IntPtr w, IntPtr l);
  [DllImport("mfsensorgroup.dll")] static extern int MFCreateSensorActivityMonitor(IMFSensorActivitiesReportCallback cb, out IMFSensorActivityMonitor m);
  [DllImport("mfplat.dll")] static extern int MFStartup(uint version, uint flags);
  [DllImport("user32.dll")] static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] static extern bool BringWindowToTop(IntPtr h);
  [DllImport("user32.dll")] static extern bool AttachThreadInput(uint a, uint b, bool attach);
  [DllImport("kernel32.dll")] static extern uint GetCurrentThreadId();
  [DllImport("user32.dll")] static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);
  [DllImport("user32.dll")] static extern short GetAsyncKeyState(int vk);
  [DllImport("dwmapi.dll")] static extern int DwmGetWindowAttribute(IntPtr h, int attr, out int value, int size);
  [DllImport("dwmapi.dll")] static extern int DwmGetWindowAttribute(IntPtr h, int attr, out RECT rect, int size);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern IntPtr FindWindow(string cls, string name);
  [StructLayout(LayoutKind.Sequential)] struct APPBARDATA { public int cbSize; public IntPtr hWnd; public uint uCallbackMessage; public uint uEdge; public RECT rc; public IntPtr lParam; }
  [DllImport("shell32.dll")] static extern UIntPtr SHAppBarMessage(uint msg, ref APPBARDATA d);

  static readonly object outLock = new object();
  static volatile bool fsActive; // a full-screen app is in front (set by the main loop)
  [StructLayout(LayoutKind.Sequential)] struct LASTINPUTINFO { public uint cbSize; public uint dwTime; }
  [DllImport("user32.dll")] static extern bool GetLastInputInfo(ref LASTINPUTINFO info);
  /** Milliseconds since the last key press or mouse move anywhere. */
  static uint IdleMs() {
    var li = new LASTINPUTINFO(); li.cbSize = (uint)Marshal.SizeOf(typeof(LASTINPUTINFO));
    return GetLastInputInfo(ref li) ? (uint)Environment.TickCount - li.dwTime : 0;
  }
  static uint self;
  static volatile bool notesOn;

  static void Send(string line) { lock (outLock) { Console.Out.WriteLine(line); Console.Out.Flush(); } }

  // ---------- the Start menu is open: its host (or Windows search) is the foreground app ----------
  // Watched with a foreground hook so Gabay can come up together with Start, as the taskbar does.
  delegate void WinEventFn(IntPtr hook, uint ev, IntPtr h, int obj, int child, uint thread, uint time);
  [DllImport("user32.dll")] static extern IntPtr SetWinEventHook(uint min, uint max, IntPtr mod, WinEventFn fn, uint pid, uint tid, uint flags);
  static WinEventFn startHook; // kept alive: Windows calls it
  static readonly Dictionary<uint, bool> startPids = new Dictionary<uint, bool>();
  static readonly object startLock = new object();
  static int startState = -1;
  static bool IsStartPid(uint pid) {
    if (pid == 0) return false;
    lock (startLock) {
      bool known;
      if (startPids.TryGetValue(pid, out known)) return known;
      bool yes = false;
      try {
        string n = Process.GetProcessById((int)pid).ProcessName;
        yes = n == "StartMenuExperienceHost" || n == "SearchHost" || n == "SearchApp";
      } catch { }
      if (startPids.Count > 64) startPids.Clear(); // process ids are reused: keep the cache small
      startPids[pid] = yes;
      return yes;
    }
  }
  static void CheckStart() {
    var fg = GetForegroundWindow();
    uint pid = 0;
    if (fg != IntPtr.Zero) GetWindowThreadProcessId(fg, out pid);
    int now = IsStartPid(pid) ? 1 : 0;
    lock (startLock) {
      if (now == startState) return;
      startState = now;
      Send("start " + now);
    }
  }
  // --- Windows key tap: Gabay opens instead of Start ---
  delegate IntPtr KbdFn(int code, IntPtr wp, IntPtr lp);
  [DllImport("user32.dll", SetLastError = true)] static extern IntPtr SetWindowsHookEx(int id, KbdFn fn, IntPtr mod, uint tid);
  [DllImport("user32.dll")] static extern IntPtr CallNextHookEx(IntPtr hook, int code, IntPtr wp, IntPtr lp);
  [DllImport("kernel32.dll", EntryPoint = "GetModuleHandleW", CharSet = CharSet.Unicode)] static extern IntPtr GetModH(string name);
  static KbdFn kbdHook; // kept alive: Windows calls it
  static volatile bool winKeyOn;
  static bool winDown, winCombo, winStarted;
  static IntPtr KbdProc(int code, IntPtr wp, IntPtr lp) {
    try {
      if (code >= 0 && winKeyOn) {
        int vk = Marshal.ReadInt32(lp), flags = Marshal.ReadInt32(lp, 8);
        bool up = wp.ToInt32() == 0x0101 || wp.ToInt32() == 0x0105;
        if ((flags & 0x10) == 0) { // LLKHF_INJECTED: our own dummy key below, and other tools' keys, never count
          if (vk == 0x5B || vk == 0x5C) {
            if (!up) { if (!winDown) { winDown = true; winCombo = false; } }
            else if (winDown) {
              winDown = false;
              if (!winCombo) {
                // A key between Win down and up keeps Start from opening (0xE8 is unassigned); Gabay opens instead.
                keybd_event(0xE8, 0, 0, UIntPtr.Zero); keybd_event(0xE8, 0, 2, UIntPtr.Zero);
                Send("winkey");
              }
            }
          } else if (winDown) winCombo = true;
        }
      }
    } catch { }
    return CallNextHookEx(IntPtr.Zero, code, wp, lp);
  }
  static void WinKey(bool on) {
    winKeyOn = on;
    if (!on) { winDown = false; return; }
    if (winStarted) return;
    winStarted = true;
    var th = new Thread(() => {
      // The helper runs below normal priority; a hook on a starved thread would lag every key and get dropped by Windows.
      Thread.CurrentThread.Priority = ThreadPriority.Highest;
      kbdHook = KbdProc;
      if (SetWindowsHookEx(13, kbdHook, GetModH(null), 0) == IntPtr.Zero) { winKeyOn = false; winStarted = false; return; } // WH_KEYBOARD_LL: no hook, Start stays as it is
      Application.Run();
    });
    th.SetApartmentState(ApartmentState.STA);
    th.IsBackground = true;
    th.Start();
  }
  static void WatchStart() {
    var th = new Thread(() => {
      startHook = (hk, ev, h, obj, child, thread, time) => { try { CheckStart(); } catch { } };
      SetWinEventHook(0x0003, 0x0003, IntPtr.Zero, startHook, 0, 0, 0); // EVENT_SYSTEM_FOREGROUND, out of context
      Application.Run();
    });
    th.SetApartmentState(ApartmentState.STA);
    th.IsBackground = true;
    th.Start();
  }

  static T W<T>(IAsyncOperation<T> op) {
    var until = DateTime.UtcNow.AddSeconds(5);
    while (op.Status == AsyncStatus.Started) { if (DateTime.UtcNow > until) { op.Cancel(); throw new TimeoutException(); } Thread.Sleep(5); }
    return op.GetResults();
  }

  static string J(string s) {
    if (s == null) return "null";
    var b = new StringBuilder("\"");
    foreach (char c in s) {
      if (c == '"') b.Append("\\\""); else if (c == '\\') b.Append("\\\\");
      else if (c < ' ') b.Append("\\u").Append(((int)c).ToString("x4"));
      else b.Append(c);
    }
    return b.Append('"').ToString();
  }

  static readonly List<Band> bands = new List<Band>(); // one per screen; the first is also what the others are made through
  internal static IntPtr bandHwnd; // the band's window, kept current by the band: its app bar requests always reach Explorer (see TrayWndProc)
  [DllImport("user32.dll")] static extern IntPtr SetThreadDpiAwarenessContext(IntPtr ctx);
  static void StartBand() {
    var ready = new ManualResetEvent(false);
    var th = new Thread(() => {
      // Per-monitor aware on this thread only: Gabay sends physical pixels, and the band must read the screen the same
      // way on every monitor and scale. Without it (Windows 10 before 1607) the band works as before, minus the checks.
      bool physical = false;
      try { physical = SetThreadDpiAwarenessContext(new IntPtr(-4)) != IntPtr.Zero; } catch { }
      bandPhysical = physical; bands.Add(new Band(self, physical)); var h0 = bands[0].Handle; ready.Set(); Application.Run();
    });
    th.SetApartmentState(ApartmentState.STA);
    th.IsBackground = true;
    th.Start();
    ready.WaitOne();
  }
  static bool bandPhysical;
  // appbar G[;G...] with G = L T R B H [notch]: one band per group (per screen). A group goes to the band already on that
  // screen, else a free one; bands left over are released. Everything runs on the band thread.

  // Gabay's own overlay windows get the tool-window style: skipTaskbar only drops the taskbar button, Alt+Tab still lists
  // a window without it. Gabay's own windows only, so it can never restyle another app.
  [DllImport("user32.dll", EntryPoint = "SetWindowLongW")] static extern int SetWindowLong(IntPtr h, int i, int v);
  static bool ToolWin(IntPtr h) {
    uint pid = 0;
    if (h == IntPtr.Zero || !IsWindow(h) || GetWindowThreadProcessId(h, out pid) == 0 || pid != self) return false;
    int ex = GetWindowLong(h, -20);
    if ((ex & 0x80) == 0) SetWindowLong(h, -20, (ex | 0x80) & ~0x00040000); // WS_EX_TOOLWINDOW, not WS_EX_APPWINDOW
    return true;
  }
  static string AppBar(string arg) {
    if (bands.Count == 0) StartBand();
    var groups = new List<int[]>(); var notches = new List<IntPtr>();
    if (arg != "off") {
      foreach (var g in arg.Split(';')) {
        var n = g.Trim().Split(' ');
        if (n.Length != 5 && n.Length != 6) return "false";
        var v = new int[5];
        for (int i = 0; i < 5; i++) v[i] = int.Parse(n[i]);
        v[4] = Math.Max(1, Math.Min(80, v[4]));
        groups.Add(v);
        notches.Add(n.Length == 6 ? new IntPtr(long.Parse(n[5])) : IntPtr.Zero); // checked in the band: Gabay's own window only
      }
      if (groups.Count > 8) return "false";
    }
    bands[0].Invoke((Action)(() => {
      var used = new List<Band>(); var todo = new List<int>();
      for (int i = 0; i < groups.Count; i++) {
        var b = bands.Find(x => !used.Contains(x) && x.Is(groups[i][0], groups[i][1]));
        if (b != null) { used.Add(b); b.Reserve(groups[i][0], groups[i][1], groups[i][2], groups[i][3], groups[i][4], notches[i]); } else todo.Add(i);
      }
      foreach (var x in bands) if (!used.Contains(x)) x.Release(); // screens that are gone or no longer wanted (or all, for off)
      foreach (var i in todo) {
        var b = bands.Find(x => !used.Contains(x) && !x.Active);
        if (b == null) { b = new Band(self, bandPhysical); bands.Add(b); }
        used.Add(b);
        b.Reserve(groups[i][0], groups[i][1], groups[i][2], groups[i][3], groups[i][4], notches[i]);
      }
    }));
    return "true";
  }

  static void Main(string[] args) {
    if (args.Length == 3 && args[0] == "--watch") { Watch(uint.Parse(args[1]), uint.Parse(args[2])); return; }
    SetProcessDPIAware();
    // Gabay reads UTF-8. The console's own code page turns a bullet in a window title into a control character, which breaks the JSON.
    Console.SetOut(new System.IO.StreamWriter(Console.OpenStandardOutput(), new UTF8Encoding(false)));
    self = args.Length > 0 ? uint.Parse(args[0]) : 0;
    new Thread(ReadCommands) { IsBackground = true }.Start();
    new Thread(MediaLoop) { IsBackground = true }.Start();
    new Thread(NotesLoop) { IsBackground = true }.Start();
    new Thread(PrivacyLoop) { IsBackground = true }.Start();
    WatchStart();
    string last = null;
    while (true) {
      try {
        CheckStart(); // the hook is the fast path; this catches a missed event
        string now = FullScreen();
        if (now != null) fsActive = now.StartsWith("fs 1");
        if (now != null && now != last) { Send(now); last = now; }
        if (coverOn) { string cv = CoverNow(); if (cv != lastCover) { lastCover = cv; Send(cv); } }
      } catch { }
      Thread.Sleep(400);
    }
  }

  // ---------- full screen: the foreground window covers its monitor and has no title bar ----------
  static string FullScreen() {
    string r = FullScreenOnly();
    // A game in a regular window that is aiming (pointer hidden and locked) also holds the mouse.
    if (r == "fs 0" && WindowedGameAiming()) return "fs 0 1";
    return r;
  }
  static bool WindowedGameAiming() {
    try {
      IntPtr h = GetForegroundWindow();
      if (h == IntPtr.Zero || h == GetShellWindow() || h == GetDesktopWindow()) return false;
      uint pid; GetWindowThreadProcessId(h, out pid);
      if (pid == self) return false;
      var mi = new MONITORINFO(); mi.cbSize = Marshal.SizeOf(typeof(MONITORINFO));
      if (!GetMonitorInfo(MonitorFromWindow(h, 2), ref mi)) return false;
      var ci = new CURSORINFO(); ci.cbSize = Marshal.SizeOf(typeof(CURSORINFO));
      bool hidden = GetCursorInfo(ref ci) && ((ci.flags & 1) == 0 || ci.hCursor == IntPtr.Zero);
      RECT c;
      bool locked = GetClipCursor(out c) && c.R - c.L > 0 && (c.L > mi.rcMonitor.L || c.T > mi.rcMonitor.T || c.R < mi.rcMonitor.R || c.B < mi.rcMonitor.B);
      return hidden && locked;
    } catch { return false; }
  }
  static string FullScreenOnly() {
    IntPtr h = GetForegroundWindow();
    if (h == IntPtr.Zero || h == GetShellWindow() || h == GetDesktopWindow() || !IsWindowVisible(h)) return "fs 0";
    uint pid; GetWindowThreadProcessId(h, out pid);
    if (pid == self) return null;
    if (IsStartPid(pid)) return "fs 0"; // Start (or its search) is over the game: the game isn't in front now
    string c = ClassOf(h);
    if (c == "Progman" || c == "WorkerW" || c == "Shell_TrayWnd") return "fs 0";
    if ((GetWindowLong(h, -16) & 0x00C00000) == 0x00C00000) return "fs 0";
    RECT r; if (!GetWindowRect(h, out r)) return "fs 0";
    var mi = new MONITORINFO(); mi.cbSize = Marshal.SizeOf(typeof(MONITORINFO));
    if (!GetMonitorInfo(MonitorFromWindow(h, 2), ref mi)) return "fs 0";
    var m = mi.rcMonitor;
    if (r.L <= m.L && r.T <= m.T && r.R >= m.R && r.B >= m.B) return "fs 1 " + m.L + " " + m.T + " " + m.R + " " + m.B + " " + (MouseCaptured(m) ? 1 : 0);
    return "fs 0";
  }

  // A game that is aiming has hidden the pointer or locked it to its window; its "pointer" then drifts to the screen
  // edges as the player looks around, which must never count as pointing at the notch.
  [StructLayout(LayoutKind.Sequential)] struct CURSORINFO { public int cbSize, flags; public IntPtr hCursor; public int x, y; }
  [DllImport("user32.dll")] static extern bool GetCursorInfo(ref CURSORINFO ci);
  [DllImport("user32.dll")] static extern bool GetClipCursor(out RECT r);
  static bool MouseCaptured(RECT m) {
    try {
      var ci = new CURSORINFO(); ci.cbSize = Marshal.SizeOf(typeof(CURSORINFO));
      if (GetCursorInfo(ref ci) && ((ci.flags & 1) == 0 || ci.hCursor == IntPtr.Zero)) return true; // hidden: ShowCursor(false), or SetCursor(NULL) as most games do
      RECT c;
      if (GetClipCursor(out c) && c.R - c.L > 0 && (c.L > m.L || c.T > m.T || c.R < m.R || c.B < m.B)) return true; // locked to less than the monitor
    } catch { }
    return false;
  }

  static string ClassOf(IntPtr h) { var s = new StringBuilder(128); GetClassName(h, s, 128); return s.ToString(); }

  // ---------- commands ----------
  static void ReadCommands() {
    try {
      string line;
      while ((line = Console.In.ReadLine()) != null) {
        var parts = line.Split(new[] { ' ' }, 3);
        if (parts.Length < 2) continue;
        string id = parts[0], cmd = parts[1], arg = parts.Length > 2 ? parts[2] : "";
        // Each request on its own pool thread: a slow one (a Bluetooth scan) must not hold up a window switch.
        ThreadPool.QueueUserWorkItem(_ => {
          string reply;
          try { reply = Run(cmd, arg); } catch { reply = "null"; }
          Send("r " + id + " " + reply);
        });
      }
    } catch { }
    // Gabay closed our stdin: it is gone. Give the reserved space back, and the taskbar setting, before leaving.
    try { if (bands.Count > 0) bands[0].Invoke((Action)(() => { foreach (var x in bands) x.Release(); })); } catch { }
    try { if (trayCtl != null) trayCtl.Invoke((Action)TrayOff); } catch { }
    try { TaskbarHide(false); } catch { }
    try { if (tbRestore >= 0) TaskbarAutoHide(tbRestore == 1); } catch { }
    Environment.Exit(0);
  }

  static string Run(string cmd, string arg) {
    switch (cmd) {
      case "vol": {
        int v = Math.Max(0, Math.Min(100, int.Parse(arg)));
        var ep = Vol(); ep.SetMasterVolumeLevelScalar(v / 100f, Guid.Empty);
        if (v > 0) ep.SetMute(false, Guid.Empty);
        return VolGet();
      }
      case "volget": return VolGet();
      case "micget": return MicGet();
      case "micset": try { Vol(1).SetMute(arg == "mute", Guid.Empty); } catch { } return MicGet();
      case "outlist": return OutList();
      case "outset": return OutSet(arg) ? "true" : "false";
      case "media": return MediaCommand(arg) ? "true" : "false";
      case "bt": return Bluetooth();
      case "notes": notesOn = arg == "on"; return "true";
      case "notedismiss": {
        try { noteListener.RemoveNotification(uint.Parse(arg)); return "true"; } catch { return "false"; }
      }
      case "noteopen": {
        string aumid = null;
        lock (noteApps) { noteApps.TryGetValue(uint.Parse(arg), out aumid); }
        // only an app id made of the characters app ids use, so nothing else can reach the command line
        if (aumid == null || !System.Text.RegularExpressions.Regex.IsMatch(aumid, @"^[A-Za-z0-9._!\-]{1,200}$")) return "false";
        try { System.Diagnostics.Process.Start(new System.Diagnostics.ProcessStartInfo("explorer.exe", "shell:AppsFolder\\" + aumid) { UseShellExecute = false }); return "true"; } catch { return "false"; }
      }
      case "appbar": return AppBar(arg);
      case "ownfocus": {
        var h = new IntPtr(long.Parse(arg));
        uint pid = 0;
        return IsWindow(h) && GetWindowThreadProcessId(h, out pid) != 0 && pid == self && Focus(h, true, true) ? "true" : "false";
      }
      case "toolwin": return ToolWin(new IntPtr(long.Parse(arg))) ? "true" : "false";
      case "clipok": return ClipOk() ? "true" : "false";
      case "clipseq": return GetClipboardSequenceNumber().ToString();
      case "mixer": return Mixer();
      case "appvol": { var a = arg.Split(' '); return AppVolume(uint.Parse(a[0]), Math.Max(0, Math.Min(100, int.Parse(a[1]))) / 100f) ? "true" : "false"; }
      case "seek": return Seek(double.Parse(arg, System.Globalization.CultureInfo.InvariantCulture)) ? "true" : "false";
      case "wins": {
        if (arg == "on") { if (shell == null) StartShell(); winsOn = true; lastWins = null; winTimer.Change(0, Timeout.Infinite); }
        else winsOn = false;
        return "true";
      }
      case "windows": return Windows();
      case "cover": {
        if (arg == "off") { coverOn = false; return "true"; }
        var cv = arg.Split(' ');
        if (cv.Length != 4) return "false";
        coverRect = new RECT { L = int.Parse(cv[0]), T = int.Parse(cv[1]), R = int.Parse(cv[2]), B = int.Parse(cv[3]) };
        lastCover = null;
        coverOn = true;
        return "true";
      }
      case "focus": return Focus(new IntPtr(long.Parse(arg))) ? "true" : "false";
      case "paste": return Paste() ? "true" : "false";
      case "close": {
        var h = new IntPtr(long.Parse(arg));
        return IsWindow(h) && Listable(h) && PostMessage(h, 0x0010, IntPtr.Zero, IntPtr.Zero) ? "true" : "false"; // WM_CLOSE
      }
      case "minimize": {
        var h = new IntPtr(long.Parse(arg));
        return IsWindow(h) && Listable(h) && ShowWindowAsync(h, 6) ? "true" : "false"; // SW_MINIMIZE
      }
      case "tbget": return TaskbarAutoHide() ? "true" : "false";
      case "tbhide": TaskbarHide(arg == "1"); return "true";
      case "tray": return Tray(arg);
      case "trayclick": return TrayClick(arg) ? "true" : "false";
      case "traywait": return TrayWait(arg);
      case "winkey": WinKey(arg == "1"); return "true";
      case "startmenu": {
        // The taskbar's own message for its Start button (WM_SYSCOMMAND SC_TASKLIST); works while it is hidden.
        var tb = ExplorerTray();
        return tb != IntPtr.Zero && PostMessage(tb, 0x0112, new IntPtr(0xF130), IntPtr.Zero) ? "true" : "false";
      }
      case "desktop": {
        // Show desktop and back, as the taskbar's far corner does (WM_COMMAND 407 to Explorer's taskbar).
        var dt = ExplorerTray();
        return dt != IntPtr.Zero && PostMessage(dt, 0x0111, new IntPtr(407), IntPtr.Zero) ? "true" : "false";
      }
      case "taskview": {
        // Windows 11 dropped the old Task View shell link, so press Win+Tab the way the keyboard would. Only on a click.
        keybd_event(0x5B, 0, 1, UIntPtr.Zero); keybd_event(0x09, 0, 0, UIntPtr.Zero);
        keybd_event(0x09, 0, 2, UIntPtr.Zero); keybd_event(0x5B, 0, 3, UIntPtr.Zero);
        return "true";
      }
      case "files": return Files(arg);
      case "appicon": {
        var png = ShellIcon(Encoding.UTF8.GetString(Convert.FromBase64String(arg)), 48);
        return png == null ? "null" : "\"" + Convert.ToBase64String(png) + "\"";
      }
      case "net": return "\"" + Net() + "\"";
      case "hw": return Hardware();
      case "dnd": return WindowsDnd() ? "true" : "false";
      case "tbset": {
        // tbset <0|1> [restore 0|1]: the restore value is put back if Gabay goes away without saying so.
        var a = arg.Split(' ');
        tbRestore = a.Length > 1 ? (a[1] == "1" ? 1 : 0) : -1;
        TaskbarAutoHide(a[0] == "1");
        return "true";
      }
    }
    return "null";
  }

  [DllImport("user32.dll")] static extern uint GetClipboardSequenceNumber();

  // ---------- per-app volume ----------
  static List<KeyValuePair<IAudioSessionControl2, uint>> Sessions() {
    var list = new List<KeyValuePair<IAudioSessionControl2, uint>>();
    var en = new MMDeviceEnumeratorComObject() as IMMDeviceEnumeratorAny;
    IMMDeviceAny dev; en.GetDefaultAudioEndpoint(0, 1, out dev);
    var iid = typeof(IAudioSessionManager2).GUID;
    object o; dev.Activate(ref iid, 23, IntPtr.Zero, out o);
    IAudioSessionEnumerator se; ((IAudioSessionManager2)o).GetSessionEnumerator(out se);
    int n; se.GetCount(out n);
    for (int i = 0; i < n; i++) {
      try {
        IAudioSessionControl2 s; se.GetSession(i, out s);
        int state; s.GetState(out state);
        if (state == 2) continue; // expired
        uint pid = 0;
        if (s.IsSystemSoundsSession() != 0) s.GetProcessId(out pid); // system sounds: pid 0
        list.Add(new KeyValuePair<IAudioSessionControl2, uint>(s, pid));
      } catch { } // one odd session must not hide the rest
    }
    return list;
  }

  static string AppName(uint pid, string path) {
    if (pid == 0) return "System sounds";
    if (path == null) return "App " + pid;
    try {
      var d = FileVersionInfo.GetVersionInfo(path).FileDescription;
      if (!string.IsNullOrWhiteSpace(d)) return d.Trim();
    } catch { }
    return System.IO.Path.GetFileNameWithoutExtension(path);
  }

  static string Mixer() {
    var seen = new Dictionary<uint, bool>();
    var sb = new StringBuilder("[");
    bool first = true;
    foreach (var kv in Sessions()) {
      uint pid = kv.Value;
      if (seen.ContainsKey(pid)) continue; // one row per app; setting it sets all its sessions
      seen[pid] = true;
      float l = ChannelLevel((IChannelAudioVolume)kv.Key);
      string path = pid == 0 ? null : ProcPath(pid);
      if (!first) sb.Append(',');
      first = false;
      sb.Append("{\"pid\":").Append(pid).Append(",\"name\":").Append(J(AppName(pid, path)))
        .Append(",\"path\":").Append(J(path)).Append(",\"volume\":").Append(Math.Round(l * 100)).Append('}');
    }
    return sb.Append(']').ToString();
  }

  static float ChannelLevel(IChannelAudioVolume v) {
    uint n; v.GetChannelCount(out n);
    float max = 0;
    for (uint i = 0; i < n; i++) { float c; v.GetChannelVolume(i, out c); if (c > max) max = c; }
    return max;
  }

  static bool AppVolume(uint pid, float level) {
    bool any = false;
    var ctx = Guid.Empty;
    foreach (var kv in Sessions()) {
      if (kv.Value != pid) continue;
      var v = (IChannelAudioVolume)kv.Key;
      uint n; v.GetChannelCount(out n);
      for (uint i = 0; i < n; i++) v.SetChannelVolume(i, level, ref ctx);
      any = true;
    }
    return any;
  }

  // ---------- camera and microphone in use ----------
  // Windows records each app's use under CapabilityAccessManager; LastUsedTimeStop = 0 means "in use right now".
  [DllImport("advapi32.dll", CharSet = CharSet.Unicode)] static extern int RegOpenKeyEx(IntPtr root, string sub, int options, int access, out IntPtr key);
  [DllImport("advapi32.dll")] static extern int RegNotifyChangeKeyValue(IntPtr key, bool subtree, int filter, IntPtr evt, bool async);

  // Reading every app's entry each second cost more CPU than the rest of the helper together, so that record is read
  // only when Windows reports a change under ConsentStore (an app starting or stopping the camera or mic), with a
  // re-check each minute as a safety net. Windows doesn't always keep that record up to date, so the microphone is
  // also checked directly: any app recording from an input device right now (a cheap check, every 1.5 s while someone
  // is at the PC).
  static IMFSensorActivityMonitor camMonitor; // kept alive for as long as the helper runs
  static void PrivacyLoop() {
    IntPtr store;
    bool watching = RegOpenKeyEx(new IntPtr(unchecked((int)0x80000001)), // HKEY_CURRENT_USER
      @"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore", 0, 0x0010 /* KEY_NOTIFY */, out store) == 0;
    var changed = new AutoResetEvent(false);
    // Live camera use; a report wakes the loop at once.
    CameraWatch cams = null;
    try {
      MFStartup(0x00020070, 0);
      var cw = new CameraWatch(); cw.Changed = () => changed.Set();
      IMFSensorActivityMonitor mon;
      if (MFCreateSensorActivityMonitor(cw, out mon) == 0) { mon.Start(); cams = cw; camMonitor = mon; }
    } catch { }
    bool armed = false, dirty = true;
    var regMic = new List<string>(); var regCam = new List<string>();
    DateTime nextRead = DateTime.MinValue;
    string last = null;
    while (true) {
      if (dirty || DateTime.UtcNow >= nextRead) {
        // Arm the notification before reading, so a change during the read still wakes the next wait.
        if (watching && !armed) {
          if (RegNotifyChangeKeyValue(store, true, 0x1 | 0x4 /* names, values */, changed.SafeWaitHandle.DangerousGetHandle(), true) == 0) armed = true;
          else watching = false;
        }
        try { regMic = InUse("microphone"); regCam = InUse("webcam"); } catch { }
        dirty = false;
        nextRead = DateTime.UtcNow.AddSeconds(watching ? 60 : 2);
      }
      var mic = new List<string>(regMic);
      try { foreach (var n in Recording()) if (!mic.Contains(n)) mic.Add(n); } catch { }
      var cam = new List<string>(regCam);
      // A process that quit or crashed mid-stream may never get a closing report: it no longer counts once it is gone.
      if (cams != null) foreach (var pid in cams.Streaming) {
        if (pid == 0) continue;
        string name = LiveProcName(pid);
        if (name != null && !cam.Contains(name)) cam.Add(name);
      }
      string now = "{\"mic\":" + Names(mic) + ",\"cam\":" + Names(cam) + "}";
      if (now != last) { Send("priv " + now); last = now; }
      int wait = fsActive || IdleMs() > 60000 ? 5000 : 1500;
      if (watching ? changed.WaitOne(wait) : false) {
        armed = false; dirty = true;
        Thread.Sleep(150); // let a burst of writes settle before reading
      } else if (!watching) Thread.Sleep(wait);
    }
  }

  // Apps with an active recording session on any input device, by name.
  static List<string> Recording() {
    var found = new List<string>();
    var en = new MMDeviceEnumeratorComObject() as IMMDeviceEnumeratorAny;
    IMMDeviceCollection col; en.EnumAudioEndpoints(1 /* capture */, 1 /* active */, out col);
    uint n; col.GetCount(out n);
    var iid = typeof(IAudioSessionManager2).GUID;
    for (uint i = 0; i < n; i++) {
      try {
        IMMDeviceAny dev; col.Item(i, out dev);
        object o; dev.Activate(ref iid, 23, IntPtr.Zero, out o);
        IAudioSessionEnumerator se; ((IAudioSessionManager2)o).GetSessionEnumerator(out se);
        int c; se.GetCount(out c);
        for (int j = 0; j < c; j++) {
          try {
            IAudioSessionControl2 s; se.GetSession(j, out s);
            int state; s.GetState(out state);
            if (state != 1) continue; // only sessions recording right now
            uint pid; s.GetProcessId(out pid);
            if (pid == 0) continue;
            string name = LiveProcName(pid);
            if (name != null && !found.Contains(name)) found.Add(name);
          } catch { }
        }
      } catch { }
    }
    return found;
  }
  static string Names(List<string> l) {
    var sb = new StringBuilder("[");
    for (int i = 0; i < l.Count; i++) { if (i > 0) sb.Append(','); sb.Append(J(l[i])); }
    return sb.Append(']').ToString();
  }
  static List<string> InUse(string cap) {
    var found = new List<string>();
    string root = @"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\" + cap;
    using (var k = Registry.CurrentUser.OpenSubKey(root)) {
      if (k == null) return found;
      foreach (var name in k.GetSubKeyNames()) {
        using (var sub = k.OpenSubKey(name)) {
          if (sub == null) continue;
          if (name == "NonPackaged") {
            foreach (var app in sub.GetSubKeyNames()) {
              using (var a = sub.OpenSubKey(app)) {
                if (a != null && Active(a)) found.Add(System.IO.Path.GetFileNameWithoutExtension(app.Replace('#', '\\')));
              }
            }
          } else if (Active(sub)) {
            int u = name.IndexOf('_');
            found.Add(u > 0 ? name.Substring(0, u) : name);
          }
        }
      }
    }
    return found;
  }
  [DllImport("kernel32.dll")] static extern ulong GetTickCount64();
  // A start from before this boot with no stop is a leftover (the app was killed or the PC shut down mid-use), not use.
  static bool Active(RegistryKey k) {
    object start = k.GetValue("LastUsedTimeStart"), stop = k.GetValue("LastUsedTimeStop");
    long bootedAt = DateTime.UtcNow.ToFileTimeUtc() - (long)GetTickCount64() * 10000;
    return start is long && (long)start >= bootedAt && stop is long && (long)stop == 0;
  }

  // ---------- clipboard privacy ----------
  // Password managers and private windows tag what they copy so clipboard history skips it. Electron can't see those
  // tags, so Gabay asks here before keeping anything.
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern uint RegisterClipboardFormat(string name);
  [DllImport("user32.dll")] static extern bool IsClipboardFormatAvailable(uint f);
  [DllImport("user32.dll")] static extern bool OpenClipboard(IntPtr h);
  [DllImport("user32.dll")] static extern bool CloseClipboard();
  [DllImport("user32.dll")] static extern IntPtr GetClipboardData(uint f);
  [DllImport("kernel32.dll")] static extern IntPtr GlobalLock(IntPtr h);
  [DllImport("kernel32.dll")] static extern bool GlobalUnlock(IntPtr h);
  static bool ClipOk() {
    if (IsClipboardFormatAvailable(RegisterClipboardFormat("ExcludeClipboardContentFromMonitorProcessing"))) return false;
    uint canInclude = RegisterClipboardFormat("CanIncludeInClipboardHistory");
    if (!IsClipboardFormatAvailable(canInclude)) return true;
    for (int i = 0; i < 5; i++) { if (OpenClipboard(IntPtr.Zero)) break; if (i == 4) return false; Thread.Sleep(20); }
    try {
      IntPtr h = GetClipboardData(canInclude);
      if (h == IntPtr.Zero) return false;
      IntPtr p = GlobalLock(h);
      if (p == IntPtr.Zero) return false;
      try { return Marshal.ReadInt32(p) != 0; } finally { GlobalUnlock(h); }
    } finally { CloseClipboard(); }
  }

  // ---------- sound output ----------
  [DllImport("ole32.dll")] static extern int PropVariantClear(ref PROPVAR v);
  static string DevString(IPropertyStore ps, string fmt, uint pid) {
    var k = new PROPKEY { fmtid = new Guid(fmt), pid = pid }; PROPVAR v;
    ps.GetValue(ref k, out v);
    try { return v.vt == 31 && v.p != IntPtr.Zero ? Marshal.PtrToStringUni(v.p) : null; } finally { PropVariantClear(ref v); }
  }
  static int DevFormFactor(IPropertyStore ps) {
    var k = new PROPKEY { fmtid = new Guid("1da5d803-d492-4edd-8c23-e0c0ffee7f0e"), pid = 0 }; PROPVAR v;
    ps.GetValue(ref k, out v);
    try { return v.vt == 19 ? (int)(uint)(long)v.p : -1; } finally { PropVariantClear(ref v); }
  }
  static List<string[]> OutDevices() {
    var list = new List<string[]>(); // id, name, kind
    var en = new MMDeviceEnumeratorComObject() as IMMDeviceEnumeratorAny;
    IMMDeviceCollection col; en.EnumAudioEndpoints(0 /* render */, 1 /* active */, out col);
    uint n; col.GetCount(out n);
    for (uint i = 0; i < n; i++) {
      try {
        IMMDeviceAny any; col.Item(i, out any);
        var dev = (IMMDeviceFull)any;
        string id; dev.GetId(out id);
        IPropertyStore ps; dev.OpenPropertyStore(0 /* STGM_READ */, out ps);
        string name = DevString(ps, "a45c254e-df1c-4efd-8020-67d146a850e0", 14) ?? "Speakers";
        int ff = DevFormFactor(ps);
        list.Add(new[] { id, name, ff == 9 ? "display" : ff == 3 || ff == 5 ? "headphones" : "speakers" });
      } catch { }
    }
    return list;
  }
  static string OutList() {
    string cur = null;
    try { var en = new MMDeviceEnumeratorComObject() as IMMDeviceEnumeratorAny; IMMDeviceAny d; en.GetDefaultAudioEndpoint(0, 1, out d); ((IMMDeviceFull)d).GetId(out cur); } catch { }
    var sb = new StringBuilder("[");
    bool first = true;
    foreach (var d in OutDevices()) {
      if (!first) sb.Append(',');
      first = false;
      sb.Append("{\"id\":").Append(J(d[0])).Append(",\"name\":").Append(J(d[1])).Append(",\"kind\":").Append(J(d[2]))
        .Append(",\"current\":").Append(d[0] == cur ? "true" : "false").Append('}');
    }
    return sb.Append(']').ToString();
  }
  // Only an id from the live list can be made the default; the same call the Windows sound menu makes (all three roles).
  static bool OutSet(string id) {
    foreach (var d in OutDevices()) {
      if (d[0] != id) continue;
      var pc = (IPolicyConfig)new PolicyConfigComObject();
      for (int role = 0; role < 3; role++) pc.SetDefaultEndpoint(id, role);
      return true;
    }
    return false;
  }

  // ---------- volume ----------
  static IAudioEndpointVolume Vol(int flow = 0) {
    var en = new MMDeviceEnumeratorComObject() as IMMDeviceEnumerator;
    IMMDevice dev; en.GetDefaultAudioEndpoint(flow, 1, out dev);
    var iid = typeof(IAudioEndpointVolume).GUID;
    IAudioEndpointVolume v; dev.Activate(ref iid, 23, 0, out v);
    return v;
  }
  // The default recording device (dataFlow 1): "true" muted, "false" not, "null" when there is none.
  static string MicGet() {
    try { bool m; Vol(1).GetMute(out m); return m ? "true" : "false"; } catch { return "null"; }
  }
  static string VolGet() {
    var ep = Vol(); float l; bool m; ep.GetMasterVolumeLevelScalar(out l); ep.GetMute(out m);
    return "{\"volume\":" + Math.Round(l * 100) + ",\"muted\":" + (m ? "true" : "false") + "}";
  }

  // ---------- open windows, in z-order (most recently used first) ----------
  // The name of a running process for the camera and mic dots, or null once it has exited. A system process whose
  // path can't be read still gives its own name, so the dot says who it is rather than "An app".
  static string LiveProcName(uint pid) {
    string p = ProcPath(pid);
    if (p != null) return System.IO.Path.GetFileNameWithoutExtension(p);
    try {
      using (var proc = Process.GetProcessById((int)pid)) { // throws once the process is gone
        string n = proc.ProcessName;
        return string.IsNullOrEmpty(n) ? "An app" : n;
      }
    } catch (ArgumentException) { return null; } // not running
    catch { return "An app"; } // running, but nothing about it can be read
  }
  static string ProcPath(uint pid) {
    IntPtr p = OpenProcess(0x1000, false, pid); // PROCESS_QUERY_LIMITED_INFORMATION
    if (p == IntPtr.Zero) return null;
    try { var s = new StringBuilder(1024); int n = s.Capacity; return QueryFullProcessImageName(p, 0, s, ref n) ? s.ToString() : null; }
    finally { CloseHandle(p); }
  }

  // Taskbar rules: visible, unowned, not a tool window, not cloaked (another desktop, a suspended Store app), titled.
  // ---------- smart hide: is a window of another app under the notch's strip of the screen? ----------
  static volatile bool coverOn;
  static RECT coverRect;
  static string lastCover;
  static string CoverNow() {
    var n = coverRect; bool hit = false;
    EnumWindows((h, l) => {
      if (IsIconic(h) || !Listable(h)) return true;
      uint pid; GetWindowThreadProcessId(h, out pid);
      if (pid == self) return true;
      RECT f;
      if (DwmGetWindowAttribute(h, 9, out f, Marshal.SizeOf(typeof(RECT))) != 0 && !GetWindowRect(h, out f)) return true; // the visible frame, not the invisible resize border
      if (f.R <= n.L || f.L >= n.R || f.B <= n.T || f.T >= n.B) return true;
      hit = true;
      return false;
    }, IntPtr.Zero);
    return hit ? "cover 1" : "cover 0";
  }

  static bool Listable(IntPtr h) {
    if (!IsWindowVisible(h) || GetWindow(h, 4) != IntPtr.Zero) return false; // owned popups belong to their owner
    if ((GetWindowLong(h, -20) & 0x80) != 0) return false; // WS_EX_TOOLWINDOW
    int cloaked; if (DwmGetWindowAttribute(h, 14, out cloaked, 4) == 0 && cloaked != 0) return false;
    if (GetWindowTextLength(h) == 0) return false;
    string c = ClassOf(h);
    return c != "Progman" && c != "Shell_TrayWnd" && c != "Shell_SecondaryTrayWnd" && c != "Windows.UI.Core.CoreWindow";
  }

  static ShellWatch shell;
  static volatile bool winsOn;
  static string lastWins;
  static readonly object winLock = new object();
  static readonly HashSet<long> flashing = new HashSet<long>();
  static long lastActive; // the last window someone used that isn't Gabay: clicking it in Gabay minimizes it
  static readonly System.Threading.Timer winTimer = new System.Threading.Timer(_ => PushWindows(), null, Timeout.Infinite, Timeout.Infinite);

  static void StartShell() {
    IntPtr fg = GetForegroundWindow(); uint fp; GetWindowThreadProcessId(fg, out fp);
    if (fp != self) lastActive = fg.ToInt64();
    var ready = new ManualResetEvent(false);
    var th = new Thread(() => { shell = new ShellWatch(); var unused = shell.Handle; shell.OnShell = OnShell; shell.Watch(); ready.Set(); Application.Run(); });
    th.SetApartmentState(ApartmentState.STA);
    th.IsBackground = true;
    th.Start();
    ready.WaitOne();
  }

  static void OnShell(int code, IntPtr h) {
    long id = h.ToInt64();
    lock (winLock) {
      if (code == 0x8006) flashing.Add(id); // HSHELL_FLASH: an app wants attention (the taskbar's orange button)
      else if ((code & 0x7FFF) == 4) { // HSHELL_WINDOWACTIVATED (and the "rude" variant)
        uint pid; GetWindowThreadProcessId(h, out pid);
        if (h != IntPtr.Zero && pid != self) lastActive = id;
        flashing.Remove(id);
      } else if (code == 2) flashing.Remove(id); // destroyed
    }
    // Several messages arrive together (open, activate, retitle): one list a moment later covers them.
    if (winsOn) winTimer.Change(120, Timeout.Infinite);
  }

  static void PushWindows() {
    if (!winsOn) return;
    try {
      string now = Windows();
      if (now != lastWins) { lastWins = now; Send("wins " + now); }
    } catch { }
  }

  static string Windows() {
    var sb = new StringBuilder("[");
    bool first = true;
    long active; HashSet<long> flash;
    lock (winLock) { active = lastActive; flash = new HashSet<long>(flashing); }
    EnumWindows((h, l) => {
      if (!Listable(h)) return true;
      uint pid; GetWindowThreadProcessId(h, out pid);
      if (pid == self) return true;
      // Store apps run inside ApplicationFrameHost; the real app is the child window from another process.
      if (ClassOf(h) == "ApplicationFrameWindow") {
        uint inner = 0, host = pid;
        EnumChildWindows(h, (c, x) => { uint cp; GetWindowThreadProcessId(c, out cp); if (cp != host) { inner = cp; return false; } return true; }, IntPtr.Zero);
        if (inner == 0) return true; // a suspended Store app with no content
        pid = inner;
      }
      var t = new StringBuilder(GetWindowTextLength(h) + 1); GetWindowText(h, t, t.Capacity);
      long id = h.ToInt64();
      if (!first) sb.Append(',');
      first = false;
      sb.Append("{\"h\":\"").Append(id).Append("\",\"t\":").Append(J(t.ToString()))
        .Append(",\"p\":").Append(J(ProcPath(pid))).Append(",\"min\":").Append(IsIconic(h) ? "true" : "false")
        .Append(",\"fg\":").Append(id == active ? "true" : "false")
        .Append(",\"flash\":").Append(flash.Contains(id) ? "true" : "false").Append('}');
      return true;
    }, IntPtr.Zero);
    return sb.Append(']').ToString();
  }

  // Windows only lets the foreground app hand focus over. Gabay is in front when this runs (it was just clicked), so
  // join its input queue for the call; if that is refused, a synthetic Alt tap lifts the lock.
  static bool Focus(IntPtr h, bool altTap = true, bool own = false) {
    if (!IsWindow(h) || (!own && !Listable(h))) return false;
    if (IsIconic(h)) ShowWindow(h, 9); // SW_RESTORE
    uint dummy;
    uint fgThread = GetWindowThreadProcessId(GetForegroundWindow(), out dummy);
    uint me = GetCurrentThreadId();
    bool attached = fgThread != 0 && fgThread != me && AttachThreadInput(me, fgThread, true);
    bool ok = SetForegroundWindow(h);
    BringWindowToTop(h);
    if (attached) AttachThreadInput(me, fgThread, false);
    if (altTap && (!ok || GetForegroundWindow() != h)) { // the Alt tap is for the launcher's own focus; paste never uses it
      keybd_event(0x12, 0, 0, UIntPtr.Zero); keybd_event(0x12, 0, 2, UIntPtr.Zero);
      ok = SetForegroundWindow(h);
    }
    return ok;
  }

  // Paste-on-click: Ctrl+V goes to the window the user was in before Gabay came up, which is the one just under
  // Gabay's own window in the z-order (or the foreground window when Gabay is not in front). Only on a click.
  static bool ModifierHeld() {
    foreach (int vk in new[] { 0x10, 0x11, 0x12, 0x5B, 0x5C }) if ((GetAsyncKeyState(vk) & 0x8000) != 0) return true; // Shift, Ctrl, Alt, Win (both sides)
    return false;
  }

  static bool Paste() {
    // Keys sent while the user still holds a modifier come out as another shortcut: wait briefly, else skip the paste.
    for (int i = 0; i < 10 && ModifierHeld(); i++) System.Threading.Thread.Sleep(50);
    if (ModifierHeld()) return false;
    IntPtr fg = GetForegroundWindow();
    uint fp; GetWindowThreadProcessId(fg, out fp);
    IntPtr target = fg;
    if (fp == self) {
      target = IntPtr.Zero;
      for (IntPtr w = GetWindow(fg, 2); w != IntPtr.Zero; w = GetWindow(w, 2)) { // GW_HWNDNEXT: the window below
        uint wp; GetWindowThreadProcessId(w, out wp);
        if (wp != self && IsWindowVisible(w) && !IsIconic(w) && Listable(w)) { target = w; break; } // minimized: Focus would restore it
      }
    }
    // Only send the keys once the target really is the foreground window; no fallback that could hit another window.
    if (target == IntPtr.Zero || !Focus(target, false) || GetForegroundWindow() != target) return false;
    System.Threading.Thread.Sleep(60); // let the window take the focus before the keys arrive
    if (ModifierHeld()) return false;
    keybd_event(0x11, 0, 0, UIntPtr.Zero); keybd_event(0x56, 0, 0, UIntPtr.Zero); // Ctrl down, V down
    keybd_event(0x56, 0, 2, UIntPtr.Zero); keybd_event(0x11, 0, 2, UIntPtr.Zero); // V up, Ctrl up
    return true;
  }

  // ---------- the Windows taskbar's own auto-hide setting ----------
  static int tbRestore = -1;
  static bool TaskbarAutoHide() {
    var d = new APPBARDATA(); d.cbSize = Marshal.SizeOf(typeof(APPBARDATA)); d.hWnd = ExplorerTray();
    return ((uint)SHAppBarMessage(4, ref d) & 1) != 0; // ABM_GETSTATE, ABS_AUTOHIDE
  }
  static void TaskbarAutoHide(bool on) {
    var d = new APPBARDATA(); d.cbSize = Marshal.SizeOf(typeof(APPBARDATA)); d.hWnd = ExplorerTray();
    d.lParam = new IntPtr(on ? 1 : 0);
    SHAppBarMessage(10, ref d); // ABM_SETSTATE
  }

  // ---------- hiding the taskbar outright ----------
  // Explorer shows its taskbars again on its own (a restart, a new monitor, Start opening), so while hidden they are
  // checked twice a second and hidden again. Nothing is changed in Explorer itself: showing the windows undoes it all.
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string cls, string name);
  static volatile bool tbHidden;
  static System.Threading.Timer tbTimer;
  static List<IntPtr> Taskbars() {
    var list = new List<IntPtr>();
    uint shell = ShellPid();
    foreach (var cls in new[] { "Shell_TrayWnd", "Shell_SecondaryTrayWnd" }) {
      var h = IntPtr.Zero;
      while ((h = FindWindowEx(IntPtr.Zero, h, cls, null)) != IntPtr.Zero) {
        if (h == trayWnd) continue;
        uint pid; GetWindowThreadProcessId(h, out pid);
        if (shell == 0 || pid == shell) list.Add(h); // Explorer's only: another taskbar tool's bar is left alone
      }
    }
    return list;
  }
  // While the taskbar is hidden outright, a small watcher outside Gabay's process tree (so Task Manager's End task
  // doesn't take it too) shows the taskbar again if Gabay ends without doing so, however it ends.
  static bool watching;
  static void SpawnWatch() {
    if (watching || self == 0) return;
    watching = true;
    try {
      string exe = Process.GetCurrentProcess().MainModule.FileName;
      // started through cmd, which exits at once: the watcher's parent is then gone, so it isn't in Gabay's tree
      var psi = new ProcessStartInfo("cmd.exe", "/d /c start \"\" /b \"" + exe + "\" --watch " + self + " " + Process.GetCurrentProcess().Id);
      psi.UseShellExecute = false; psi.CreateNoWindow = true;
      Process.Start(psi);
    } catch { watching = false; }
  }
  // It waits for Gabay or this helper, whichever ends first: a restarted helper hides the taskbar again and starts its
  // own watcher, and a helper that is not restarted no longer leaves the taskbar hidden.
  static void Watch(uint pid, uint helper) {
    bool fresh;
    using (new Mutex(true, "Local\\GabayTaskbarWatch" + helper, out fresh)) {
      if (!fresh) return; // one watcher per helper
      Process g = null, me = null;
      try { g = Process.GetProcessById((int)pid); me = Process.GetProcessById((int)helper); } catch { } // gone already
      try { while (g != null && me != null && !g.HasExited && !me.HasExited) Thread.Sleep(500); } catch { }
      if (g != null) g.Dispose();
      if (me != null) me.Dispose();
      Thread.Sleep(1500); // a normal quit has already restored it; a restarted Gabay or helper hides it again if it wants
      foreach (var h in Taskbars()) if (!IsWindowVisible(h)) ShowWindow(h, 8); // SW_SHOWNA
    }
  }
  static void TaskbarHide(bool on) {
    if (on) SpawnWatch();
    lock (Taskbars_lock) {
      tbHidden = on;
      if (on) {
        if (tbTimer == null) tbTimer = new System.Threading.Timer(_ => KeepHidden(), null, 0, 500);
        else tbTimer.Change(0, 500);
      } else {
        if (tbTimer != null) tbTimer.Change(Timeout.Infinite, Timeout.Infinite);
        foreach (var h in Taskbars()) if (!IsWindowVisible(h)) ShowWindow(h, 8); // SW_SHOWNA: back, without taking focus
      }
    }
  }
  static readonly object Taskbars_lock = new object();
  static void KeepHidden() {
    lock (Taskbars_lock) {
      if (!tbHidden) return;
      foreach (var h in Taskbars()) if (IsWindowVisible(h)) ShowWindow(h, 0); // SW_HIDE
    }
  }

  // ---------- tray icons (Gabay as the notification area) ----------
  // Apps hand their tray icons to the first window of class Shell_TrayWnd. While on, Gabay owns such a window, kept
  // ahead of Explorer's, so icons come here. Every message is passed on to Explorer unchanged and Explorer's answer
  // returned, so its own tray stays complete and nothing is lost when Gabay stops: the window simply goes away.
  [StructLayout(LayoutKind.Sequential)] struct COPYDATASTRUCT { public IntPtr dwData; public int cbData; public IntPtr lpData; }
  [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)] struct TRAYDATA {
    public int sig; public uint msg; public uint cbSize; public uint hWnd; public uint uID; public uint uFlags; public uint uCallbackMessage; public uint hIcon;
    [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 128)] public string szTip;
    public uint dwState; public uint dwStateMask;
    [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 256)] public string szInfo;
    public uint uVersion;
    [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 64)] public string szInfoTitle;
    public uint dwInfoFlags; public Guid guidItem; public uint hBalloonIcon;
  }
  [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)] struct WNDCLASSEX {
    public int cbSize; public uint style; public WndProcFn lpfnWndProc; public int cbClsExtra; public int cbWndExtra; public IntPtr hInstance;
    public IntPtr hIcon; public IntPtr hCursor; public IntPtr hbrBackground; public string lpszMenuName; public string lpszClassName; public IntPtr hIconSm;
  }
  [StructLayout(LayoutKind.Sequential)] struct POINT { public int X; public int Y; }
  delegate IntPtr WndProcFn(IntPtr h, uint m, IntPtr w, IntPtr l);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern ushort RegisterClassEx(ref WNDCLASSEX c);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern IntPtr CreateWindowEx(uint ex, string cls, string name, uint style, int x, int y, int w, int h, IntPtr parent, IntPtr menu, IntPtr inst, IntPtr p);
  [DllImport("user32.dll")] static extern bool DestroyWindow(IntPtr h);
  [DllImport("user32.dll")] static extern IntPtr DefWindowProc(IntPtr h, uint m, IntPtr w, IntPtr l);
  [DllImport("user32.dll")] static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int w, int hh, uint flags);
  [DllImport("user32.dll")] static extern IntPtr SendMessageTimeout(IntPtr h, uint m, IntPtr w, IntPtr l, uint flags, uint ms, out IntPtr result);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern uint RegisterWindowMessage(string s);
  [DllImport("user32.dll")] static extern bool SendNotifyMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
  [DllImport("user32.dll")] static extern bool GetCursorPos(out POINT p);
  [DllImport("user32.dll")] static extern bool AllowSetForegroundWindow(uint pid);
  [DllImport("user32.dll")] static extern bool InSendMessage();
  [DllImport("kernel32.dll", CharSet = CharSet.Unicode)] static extern IntPtr GetModuleHandle(string name);

  class TrayItem { public string key; public IntPtr hwnd; public uint uid; public uint cb; public uint ver; public string tip = ""; public string icon; public bool hidden; public uint pid; }
  static readonly Dictionary<string, TrayItem> trayItems = new Dictionary<string, TrayItem>();
  static readonly object trayLock = new object();
  static WndProcFn trayProc; // kept alive: Windows calls it
  static IntPtr trayWnd = IntPtr.Zero;
  static Control trayCtl;
  static System.Windows.Forms.Timer trayRaise;
  static System.Threading.Timer trayPush;
  static uint trayOwnerPid; // Gabay itself: its own tray icon isn't shown in its dock
  static string lastTray;

  // Explorer's own taskbar: the Shell_TrayWnd of the process that owns the desktop. Not just "any one but Gabay's":
  // other taskbar tools (RetroBar and the like) make one too, and forwarding to them could loop back here.
  static uint ShellPid() { uint pid = 0; var sh = GetShellWindow(); if (sh != IntPtr.Zero) GetWindowThreadProcessId(sh, out pid); return pid; }
  static IntPtr ExplorerTray() {
    uint shell = ShellPid();
    var h = IntPtr.Zero;
    while ((h = FindWindowEx(IntPtr.Zero, h, "Shell_TrayWnd", null)) != IntPtr.Zero) {
      if (h == trayWnd) continue;
      uint pid; GetWindowThreadProcessId(h, out pid);
      if (shell == 0 || pid == shell) return h;
    }
    return IntPtr.Zero;
  }
  [ThreadStatic] static int forwarding; // a forwarded message that comes back here is not sent on again

  static string Tray(string arg) {
    var a = arg.Split(' ');
    lock (trayLock) {
      if (trayCtl == null) {
        var ready = new ManualResetEvent(false);
        var th = new Thread(() => { trayCtl = new Control(); var unused = trayCtl.Handle; ready.Set(); Application.Run(); });
        th.SetApartmentState(ApartmentState.STA);
        th.IsBackground = true;
        th.Start();
        ready.WaitOne();
      }
    }
    if (a[0] == "on") {
      trayOwnerPid = a.Length > 1 ? uint.Parse(a[1]) : 0;
      trayCtl.Invoke((Action)TrayOn);
    } else trayCtl.Invoke((Action)TrayOff);
    return "true";
  }

  // Another program (not Explorer, not Gabay) already acting as the tray, like RetroBar.
  static bool ForeignTray() {
    uint shell = ShellPid();
    var h = IntPtr.Zero;
    while ((h = FindWindowEx(IntPtr.Zero, h, "Shell_TrayWnd", null)) != IntPtr.Zero) {
      if (h == trayWnd) continue;
      uint pid; GetWindowThreadProcessId(h, out pid);
      if (shell != 0 && pid != shell) return true;
    }
    return false;
  }

  static void TrayOn() {
    if (trayWnd != IntPtr.Zero) return;
    if (ForeignTray()) return; // leave the tray to the tool that has it; Gabay's dock just shows no tray icons
    if (trayProc == null) {
      trayProc = TrayWndProc;
      var c = new WNDCLASSEX();
      c.cbSize = Marshal.SizeOf(typeof(WNDCLASSEX)); c.lpfnWndProc = trayProc; c.hInstance = GetModuleHandle(null); c.lpszClassName = "Shell_TrayWnd";
      RegisterClassEx(ref c);
    }
    // a hidden, zero-size tool window: nothing on screen, and nothing that can take focus
    trayWnd = CreateWindowEx(0x00000008 | 0x00000080, "Shell_TrayWnd", "", 0x80000000, 0, 0, 0, 0, IntPtr.Zero, IntPtr.Zero, GetModuleHandle(null), IntPtr.Zero);
    if (trayWnd == IntPtr.Zero) return;
    RaiseTray();
    if (trayRaise == null) { trayRaise = new System.Windows.Forms.Timer(); trayRaise.Interval = 500; trayRaise.Tick += (s, e) => RaiseTray(); }
    trayRaise.Start();
    if (trayPush == null) trayPush = new System.Threading.Timer(_ => PushTray(), null, Timeout.Infinite, Timeout.Infinite);
    // ask every app to hand its icons over again (what Explorer does when it restarts)
    SendNotifyMessage(new IntPtr(0xffff), RegisterWindowMessage("TaskbarCreated"), IntPtr.Zero, IntPtr.Zero);
  }

  static void TrayOff() {
    if (trayRaise != null) trayRaise.Stop();
    if (trayWnd != IntPtr.Zero) { DestroyWindow(trayWnd); trayWnd = IntPtr.Zero; }
    lock (trayLock) trayItems.Clear();
    lastTray = null;
    Send("tray []");
  }

  // For one app bar request of the band's, Explorer's taskbar window is the one found (see Band.Bar): Gabay's steps to
  // the back, and TrayBack puts it in front again. False when Gabay's isn't the one in front.
  internal static bool TrayAside() {
    var t = trayWnd;
    if (t == IntPtr.Zero || FindWindow("Shell_TrayWnd", null) != t) return false;
    return SetWindowPos(t, new IntPtr(1), 0, 0, 0, 0, 0x0001 | 0x0002 | 0x0010); // HWND_BOTTOM (no longer topmost), no move/size/activate
  }
  internal static void TrayBack() { RaiseTray(); }

  // Apps find the tray with FindWindow, which takes the first in z-order: stay ahead of Explorer's.
  static void RaiseTray() {
    if (trayWnd == IntPtr.Zero) return;
    var first = FindWindow("Shell_TrayWnd", null);
    if (first == trayWnd) return;
    // another taskbar tool holds the tray: step aside rather than fight it for every icon
    uint pid; GetWindowThreadProcessId(first, out pid);
    if (first != IntPtr.Zero && pid != ShellPid()) return;
    SetWindowPos(trayWnd, new IntPtr(-1), 0, 0, 0, 0, 0x0001 | 0x0002 | 0x0010); // topmost, no move/size/activate
  }

  static IntPtr TrayWndProc(IntPtr h, uint m, IntPtr w, IntPtr l) {
    // Commands meant for the taskbar (Show desktop is WM_COMMAND 407, from Shell.Application and other apps), its
    // hotkeys and its private messages: passed straight on to Explorer, sent or posted the way they came.
    if (m == 0x0111 || m == 0x0312 || (m >= 0x0400 && m < 0x8000)) {
      var tb = ExplorerTray();
      if (tb == IntPtr.Zero || forwarding > 0) return IntPtr.Zero;
      if (!InSendMessage()) { PostMessage(tb, m, w, l); return IntPtr.Zero; }
      IntPtr r;
      forwarding++;
      try { return SendMessageTimeout(tb, m, w, l, 0x0002, 3000, out r) != IntPtr.Zero ? r : IntPtr.Zero; } finally { forwarding--; }
    }
    if (m != 0x004A || l == IntPtr.Zero) return DefWindowProc(h, m, w, l); // the rest: WM_COPYDATA
    try {
      var cds = (COPYDATASTRUCT)Marshal.PtrToStructure(l, typeof(COPYDATASTRUCT));
      if (cds.dwData == new IntPtr(1)) ReadTray(cds);
    } catch { } // a malformed message from some app must not take the helper down
    // Explorer still gets everything, tray icons and app bar requests alike, and its answer is the answer.
    // While one message is being passed on, others that arrive meanwhile are not sent on (that is how a message that
    // comes back from Explorer can't loop), except the band's own app bar requests: those come from Gabay's helper,
    // never from Explorer, and dropping one would leave Explorer without the band. wParam is the app bar's window.
    var ex = ExplorerTray();
    IntPtr res = IntPtr.Zero;
    if (ex == IntPtr.Zero || (forwarding > 0 && (w == IntPtr.Zero || w != bandHwnd))) return new IntPtr(1);
    forwarding++;
    try { if (SendMessageTimeout(ex, m, w, l, 0x0002, 3000, out res) != IntPtr.Zero) return res; } finally { forwarding--; } // SMTO_ABORTIFHUNG
    return new IntPtr(1);
  }

  static void ReadTray(COPYDATASTRUCT cds) {
    int head = 8 + 24; // signature, message, then the start of NOTIFYICONDATA
    int full = Marshal.SizeOf(typeof(TRAYDATA));
    if (cds.lpData == IntPtr.Zero || cds.cbData < head) return;
    // copy what was sent into a zeroed buffer of the full size, so a short (older) struct reads as empty fields
    var buf = Marshal.AllocHGlobal(full);
    TRAYDATA d;
    try {
      var bytes = new byte[full];
      Marshal.Copy(cds.lpData, bytes, 0, Math.Min(cds.cbData, full));
      Marshal.Copy(bytes, 0, buf, full);
      d = (TRAYDATA)Marshal.PtrToStructure(buf, typeof(TRAYDATA));
    } finally { Marshal.FreeHGlobal(buf); }
    if (d.sig != 0x34753423) return;
    var hwnd = new IntPtr(unchecked((int)d.hWnd));
    bool byGuid = (d.uFlags & 0x20) != 0 && d.guidItem != Guid.Empty;
    string key = byGuid ? d.guidItem.ToString("N") : ((long)hwnd).ToString() + "-" + d.uID;
    lock (trayLock) {
      TrayItem it;
      trayItems.TryGetValue(key, out it);
      switch (d.msg) {
        case 0: // NIM_ADD
        case 1: // NIM_MODIFY
          if (it == null) {
            if (hwnd == IntPtr.Zero || !IsWindow(hwnd)) return;
            it = new TrayItem { key = key };
            trayItems[key] = it;
          }
          if (hwnd != IntPtr.Zero) { it.hwnd = hwnd; uint pid; GetWindowThreadProcessId(hwnd, out pid); it.pid = pid; }
          it.uid = d.uID;
          if ((d.uFlags & 0x01) != 0) it.cb = d.uCallbackMessage;
          if ((d.uFlags & 0x04) != 0) it.tip = d.szTip ?? "";
          if ((d.uFlags & 0x08) != 0 && (d.dwStateMask & 1) != 0) it.hidden = (d.dwState & 1) != 0; // NIS_HIDDEN
          if ((d.uFlags & 0x02) != 0) it.icon = IconPng(new IntPtr(unchecked((int)d.hIcon)));
          break;
        case 2: // NIM_DELETE
          if (it != null) trayItems.Remove(key);
          break;
        case 4: // NIM_SETVERSION
          if (it != null) it.ver = d.uVersion;
          break;
        default: return;
      }
    }
    if (trayPush != null) trayPush.Change(250, Timeout.Infinite);
  }

  // The icon now, as a small PNG: the app may destroy or change its icon handle later.
  static string IconPng(IntPtr hIcon) {
    if (hIcon == IntPtr.Zero) return null;
    try {
      using (var ic = System.Drawing.Icon.FromHandle(hIcon))
      using (var bmp = new System.Drawing.Bitmap(32, 32, System.Drawing.Imaging.PixelFormat.Format32bppArgb))
      using (var g = System.Drawing.Graphics.FromImage(bmp))
      using (var ms = new System.IO.MemoryStream()) {
        g.InterpolationMode = System.Drawing.Drawing2D.InterpolationMode.HighQualityBicubic;
        g.DrawIcon(ic, new System.Drawing.Rectangle(0, 0, 32, 32));
        bmp.Save(ms, System.Drawing.Imaging.ImageFormat.Png);
        return "data:image/png;base64," + Convert.ToBase64String(ms.ToArray());
      }
    } catch { return null; }
  }

  static void PushTray() {
    var sb = new StringBuilder("[");
    lock (trayLock) {
      var dead = new List<string>();
      foreach (var it in trayItems.Values) {
        if (!IsWindow(it.hwnd)) { dead.Add(it.key); continue; } // the app quit without removing its icon
        if (it.hidden || it.icon == null || it.pid == trayOwnerPid) continue;
        if (sb.Length > 1) sb.Append(',');
        sb.Append("{\"id\":").Append(J(it.key)).Append(",\"tip\":").Append(J(it.tip)).Append(",\"icon\":").Append(J(it.icon)).Append('}');
      }
      foreach (var k in dead) trayItems.Remove(k);
    }
    var now = sb.Append(']').ToString();
    if (trayWnd != IntPtr.Zero && now != lastTray) { lastTray = now; Send("tray " + now); }
    if (trayWnd != IntPtr.Zero) trayPush.Change(3000, Timeout.Infinite); // and again now and then, to drop icons of apps that quit
  }

  // A click on an icon, sent the way Explorer sends it: to the app's window, with the message it asked for.
  static bool TrayClick(string arg) {
    var a = arg.Split(' ');
    if (a.Length < 2) return false;
    TrayItem it;
    lock (trayLock) { if (!trayItems.TryGetValue(a[0], out it)) return false; }
    if (it.cb == 0 || !IsWindow(it.hwnd)) return false;
    POINT p; GetCursorPos(out p);
    bool right = a[1] == "r";
    uint down = right ? 0x0204u : 0x0201u, up = right ? 0x0205u : 0x0202u;
    // Gabay is in front (it was just clicked): let the app come forward to show its window or menu. Only the
    // foreground app may grant that, so join Gabay's input queue for the call (as Focus does).
    uint dummy;
    uint fgThread = GetWindowThreadProcessId(GetForegroundWindow(), out dummy);
    uint me = GetCurrentThreadId();
    bool attached = fgThread != 0 && fgThread != me && AttachThreadInput(me, fgThread, true);
    AllowSetForegroundWindow(it.pid);
    if (attached) AttachThreadInput(me, fgThread, false);
    var hwnd = it.hwnd; var cb = it.cb; var uid = it.uid;
    Func<uint, bool> post;
    if (it.ver >= 4) {
      var wp = new IntPtr((p.X & 0xffff) | ((p.Y & 0xffff) << 16));
      post = msg => PostMessage(hwnd, cb, wp, new IntPtr((int)(msg & 0xffff) | (int)((uid & 0xffff) << 16)));
    } else {
      post = msg => PostMessage(hwnd, cb, new IntPtr((int)uid), new IntPtr((int)msg));
    }
    post(down); post(up);
    if (it.ver >= 3) post(right ? 0x007Bu : 0x0400u); // WM_CONTEXTMENU or NIN_SELECT
    return true;
  }

  // After a right-click, while the app's menu is open, Gabay stays open under it. A menu is a visible popup menu
  // window of that app, or (for apps that draw their own) a visible caption-less window of that app in front.
  static bool MenuOpen(uint pid) {
    var h = IntPtr.Zero;
    while ((h = FindWindowEx(IntPtr.Zero, h, "#32768", null)) != IntPtr.Zero) {
      if (!IsWindowVisible(h)) continue;
      uint p; GetWindowThreadProcessId(h, out p);
      if (p == pid) return true;
    }
    var fg = GetForegroundWindow();
    if (fg == IntPtr.Zero || !IsWindowVisible(fg)) return false;
    uint q; GetWindowThreadProcessId(fg, out q);
    if (q != pid || (GetWindowLong(fg, -16) & 0x00C00000) == 0x00C00000) return false; // WS_CAPTION: a real window
    // apps with frameless main windows (Discord, Spotify, Steam) come to the front after "Open": that is no menu
    RECT r; var mi = new MONITORINFO(); mi.cbSize = Marshal.SizeOf(typeof(MONITORINFO));
    if (!GetWindowRect(fg, out r) || !GetMonitorInfo(MonitorFromWindow(fg, 2), ref mi)) return false;
    return (r.R - r.L) * 2 <= mi.rcMonitor.R - mi.rcMonitor.L && (r.B - r.T) * 10 <= (mi.rcMonitor.B - mi.rcMonitor.T) * 8;
  }
  static string TrayWait(string arg) {
    var a = arg.Split(' ');
    if (a.Length < 2) return "false";
    TrayItem it;
    lock (trayLock) { if (!trayItems.TryGetValue(a[0], out it)) return "false"; }
    int grace = Math.Max(0, Math.Min(3000, int.Parse(a[1])));
    int t0 = Environment.TickCount;
    bool seen = false;
    while (Environment.TickCount - t0 < 6000) {
      if (MenuOpen(it.pid)) seen = true;
      else if (seen || Environment.TickCount - t0 >= grace) return "false";
      Thread.Sleep(80);
    }
    return "true";
  }

  // ---------- app icons: what the shell itself shows (Start, Explorer) ----------
  // Asking the shell handles every kind of entry the same way: a shortcut's own icon file or its place inside a dll,
  // Store apps, Steam and other launcher links, and Windows tools that only exist in the Apps folder.
  [StructLayout(LayoutKind.Sequential)] struct ISIZE { public int cx, cy; }
  [ComImport, Guid("bcc18b79-ba16-442f-80c4-8a59c30c463b"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
  interface IShellItemImageFactory { [PreserveSig] int GetImage(ISIZE size, int flags, out IntPtr hbm); }
  [DllImport("shell32.dll", CharSet = CharSet.Unicode)] static extern int SHCreateItemFromParsingName(string path, IntPtr pbc, ref Guid riid, [MarshalAs(UnmanagedType.Interface)] out IShellItemImageFactory item);
  [StructLayout(LayoutKind.Sequential)] struct DIBBITMAP { public int bmType, bmWidth, bmHeight, bmWidthBytes; public ushort bmPlanes, bmBitsPixel; public IntPtr bmBits; }
  [StructLayout(LayoutKind.Sequential)] struct DIBHEADER { public int biSize, biWidth, biHeight; public ushort biPlanes, biBitCount; public int biCompression, biSizeImage, biXPelsPerMeter, biYPelsPerMeter, biClrUsed, biClrImportant; }
  [StructLayout(LayoutKind.Sequential)] struct DIBSECTION { public DIBBITMAP dsBm; public DIBHEADER dsBmih; public int f0, f1, f2; public IntPtr dshSection; public int dsOffset; }
  [DllImport("gdi32.dll")] static extern int GetObject(IntPtr h, int size, out DIBSECTION ds);
  [DllImport("gdi32.dll")] static extern bool DeleteObject(IntPtr h);

  static byte[] ShellIcon(string path, int px) {
    byte[] result = null;
    // the shell wants a single-threaded apartment for this
    var th = new Thread(() => {
      IntPtr hbm = IntPtr.Zero;
      try {
        var iid = new Guid("bcc18b79-ba16-442f-80c4-8a59c30c463b");
        IShellItemImageFactory f;
        if (SHCreateItemFromParsingName(path, IntPtr.Zero, ref iid, out f) != 0 || f == null) return;
        if (f.GetImage(new ISIZE { cx = px, cy = px }, 0x4 | 0x1, out hbm) != 0 || hbm == IntPtr.Zero) return; // SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK
        DIBSECTION ds;
        if (GetObject(hbm, Marshal.SizeOf(typeof(DIBSECTION)), out ds) == 0 || ds.dsBm.bmBits == IntPtr.Zero || ds.dsBm.bmBitsPixel != 32) return;
        int w = ds.dsBm.bmWidth, h = ds.dsBm.bmHeight, stride = ds.dsBm.bmWidthBytes;
        if (w <= 0 || h <= 0 || w > 512 || h > 512) return;
        bool bottomUp = ds.dsBmih.biHeight > 0;
        var raw = new byte[stride * h];
        Marshal.Copy(ds.dsBm.bmBits, raw, 0, raw.Length);
        bool anyAlpha = false; // old icons carry no alpha at all: then every pixel is solid
        for (int i = 3; i < raw.Length; i += 4) if (raw[i] != 0) { anyAlpha = true; break; }
        using (var bmp = new System.Drawing.Bitmap(w, h, System.Drawing.Imaging.PixelFormat.Format32bppArgb)) {
          var bd = bmp.LockBits(new System.Drawing.Rectangle(0, 0, w, h), System.Drawing.Imaging.ImageLockMode.WriteOnly, System.Drawing.Imaging.PixelFormat.Format32bppArgb);
          var row = new byte[w * 4];
          for (int y = 0; y < h; y++) {
            int src = (bottomUp ? h - 1 - y : y) * stride;
            for (int x = 0; x < w; x++) {
              int s = src + x * 4, d = x * 4;
              int a = anyAlpha ? raw[s + 3] : 255;
              // the shell hands premultiplied colour; PNG wants it straight
              for (int c = 0; c < 3; c++) row[d + c] = (byte)(a == 0 ? 0 : Math.Min(255, raw[s + c] * 255 / a));
              row[d + 3] = (byte)a;
            }
            Marshal.Copy(row, 0, bd.Scan0 + y * bd.Stride, row.Length);
          }
          bmp.UnlockBits(bd);
          var outBmp = bmp;
          if (w > px || h > px) { // SIIGBF_BIGGERSIZEOK can return up to 256 px; keep what is sent over IPC small
            outBmp = new System.Drawing.Bitmap(px, px, System.Drawing.Imaging.PixelFormat.Format32bppArgb);
            using (var g = System.Drawing.Graphics.FromImage(outBmp)) {
              g.InterpolationMode = System.Drawing.Drawing2D.InterpolationMode.HighQualityBicubic;
              g.PixelOffsetMode = System.Drawing.Drawing2D.PixelOffsetMode.HighQuality;
              g.CompositingMode = System.Drawing.Drawing2D.CompositingMode.SourceCopy;
              g.DrawImage(bmp, 0, 0, px, px);
            }
          }
          try {
            using (var ms = new System.IO.MemoryStream()) { outBmp.Save(ms, System.Drawing.Imaging.ImageFormat.Png); result = ms.ToArray(); }
          } finally { if (outBmp != bmp) outBmp.Dispose(); }
        }
      } catch { result = null; }
      finally { if (hbm != IntPtr.Zero) DeleteObject(hbm); }
    });
    th.SetApartmentState(ApartmentState.STA);
    th.IsBackground = true;
    th.Start();
    th.Join(6000);
    return result;
  }

  // ---------- files: Windows' own search index (what Explorer's search box uses) ----------
  // Only names in the user's own folders, newest first; nothing is indexed or stored by Gabay itself.
  // Each word becomes a filename prefix match. Words keep only letters, digits and . - _ so no query text can reach
  // the SQL as anything but a search term.
  static string Files(string arg) {
    string q = Encoding.UTF8.GetString(Convert.FromBase64String(arg));
    var words = new List<string>();
    foreach (var w in q.Split(new[] { ' ' }, StringSplitOptions.RemoveEmptyEntries)) {
      var clean = new StringBuilder();
      foreach (char c in w) if (char.IsLetterOrDigit(c) || c == '.' || c == '-' || c == '_') clean.Append(c);
      if (clean.Length > 0 && clean.Length <= 40) words.Add(clean.ToString());
      if (words.Count == 4) break;
    }
    if (words.Count == 0) return "[]";
    string home = Environment.GetFolderPath(Environment.SpecialFolder.UserProfile);
    if (string.IsNullOrEmpty(home) || home.IndexOf('\'') >= 0) return "[]";
    var sql = new StringBuilder("SELECT TOP 30 System.ItemPathDisplay, System.ItemNameDisplay FROM SystemIndex WHERE SCOPE='file:");
    sql.Append(home).Append("'");
    foreach (var w in words) sql.Append(" AND CONTAINS(System.FileName, '\"").Append(w).Append("*\"')");
    sql.Append(" ORDER BY System.DateModified DESC");
    var b = new StringBuilder("[");
    int n = 0;
    try {
      using (var c = new System.Data.OleDb.OleDbConnection("Provider=Search.CollatorDSO;Extended Properties='Application=Windows';")) {
        c.Open();
        using (var cmd = new System.Data.OleDb.OleDbCommand(sql.ToString(), c)) {
          cmd.CommandTimeout = 5;
          using (var r = cmd.ExecuteReader()) {
            while (r.Read() && n < 8) {
              string p = r.IsDBNull(0) ? null : r.GetString(0);
              string name = r.IsDBNull(1) ? null : r.GetString(1);
              if (p == null || name == null) continue;
              // app data, hidden and dot folders are noise here
              if (p.IndexOf("\\AppData\\", StringComparison.OrdinalIgnoreCase) >= 0 || p.IndexOf("\\.", StringComparison.Ordinal) >= 0) continue;
              if (n > 0) b.Append(',');
              b.Append("{\"p\":").Append(J(p)).Append(",\"n\":").Append(J(name)).Append('}');
              n++;
            }
          }
        }
      }
    } catch { return "[]"; } // Windows Search off or not ready: no file results, apps still work
    return b.Append(']').ToString();
  }

  // ---------- now playing ----------
  static GlobalSystemMediaTransportControlsSessionManager media;
  static string artKey = "";

  static void MediaLoop() {
    while (media == null) {
      try { media = W(GlobalSystemMediaTransportControlsSessionManager.RequestAsync()); } catch { Thread.Sleep(10000); }
    }
    string last = null;
    while (true) {
      try {
        string now = MediaJson();
        if (now != last) { Send("media " + now); last = now; }
      } catch { }
      Thread.Sleep(fsActive ? 3000 : 1000); // slower while a game or video is in front
    }
  }

  static string MediaJson() {
    var s = media.GetCurrentSession();
    if (s == null) { artKey = ""; return "null"; }
    var p = W(s.TryGetMediaPropertiesAsync());
    var tl = s.GetTimelineProperties();
    bool playing = s.GetPlaybackInfo().PlaybackStatus == GlobalSystemMediaTransportControlsSessionPlaybackStatus.Playing;
    string key = p.Title + "|" + p.Artist;
    var sb = new StringBuilder("{\"title\":").Append(J(p.Title)).Append(",\"artist\":").Append(J(p.Artist))
      .Append(",\"app\":").Append(J(s.SourceAppUserModelId)).Append(",\"playing\":").Append(playing ? "true" : "false")
      .Append(",\"duration\":").Append(Math.Round((tl.EndTime - tl.StartTime).TotalSeconds));
    // Position moves on its own; it is left out so a line is sent only when something a person would notice changes.
    if (key != artKey) {
      artKey = key;
      string art = "";
      try {
        if (p.Thumbnail != null) {
          var st = W(p.Thumbnail.OpenReadAsync());
          if (st.Size > 0 && st.Size <= 400000) {
            var rd = new DataReader(st.GetInputStreamAt(0));
            W(rd.LoadAsync((uint)st.Size));
            var bytes = new byte[st.Size]; rd.ReadBytes(bytes);
            art = (st.ContentType ?? "image/png") + ";base64," + Convert.ToBase64String(bytes);
          }
        }
      } catch { }
      sb.Append(",\"art\":").Append(J(art));
    }
    return sb.Append('}').ToString();
  }

  static bool Seek(double seconds) {
    if (media == null) return false;
    var s = media.GetCurrentSession();
    if (s == null) return false;
    var tl = s.GetTimelineProperties();
    long ticks = tl.StartTime.Ticks + (long)(Math.Max(0, seconds) * TimeSpan.TicksPerSecond);
    return W(s.TryChangePlaybackPositionAsync(ticks));
  }

  static bool MediaCommand(string c) {
    if (media == null) return false;
    var s = media.GetCurrentSession();
    if (s == null) return false;
    var op = c == "next" ? s.TrySkipNextAsync() : c == "prev" ? s.TrySkipPreviousAsync() : s.TryTogglePlayPauseAsync();
    return W(op);
  }

  // ---------- notifications: new toasts only, text is never kept ----------
  // Access depends on Windows' privacy settings (Settings > Privacy > Notifications), which differ between PCs. It is
  // reported to Gabay and re-checked (every 10 s while blocked, every 30 s while allowed), so turning access on later
  // works without restarting Gabay.
  static UserNotificationListener noteListener;
  static readonly Dictionary<uint, string> noteApps = new Dictionary<uint, string>(); // id -> the app's id only, never text
  static void NotesLoop() {
    UserNotificationListener l;
    try { l = UserNotificationListener.Current; noteListener = l; } catch { Send("noteaccess Unavailable"); return; }
    var seen = new HashSet<uint>();
    bool primed = false;
    string access = null;
    int tick = 0;
    while (true) {
      try {
        if (access != "Allowed" || tick++ % 25 == 0) {
          string status;
          try { status = l.GetAccessStatus().ToString(); } catch { status = "Unavailable"; }
          if (status != access) { access = status; Send("noteaccess " + status); primed = false; seen.Clear(); }
        }
        if (access != "Allowed") { Thread.Sleep(10000); continue; }
        if (!notesOn) { primed = false; seen.Clear(); Thread.Sleep(1000); continue; }
        var list = W(l.GetNotificationsAsync(NotificationKinds.Toast));
        var now = new HashSet<uint>();
        foreach (var n in list) {
          now.Add(n.Id);
          if (!primed || seen.Contains(n.Id)) continue; // what was already there when notes turned on is old news
          string app = null, title = null, body = null;
          try { app = n.AppInfo.DisplayInfo.DisplayName; } catch { }
          try { lock (noteApps) { if (noteApps.Count > 80) noteApps.Clear(); noteApps[n.Id] = n.AppInfo.AppUserModelId; } } catch { }
          try {
            var b = n.Notification.Visual.GetBinding(KnownNotificationBindings.ToastGeneric);
            if (b != null) {
              var t = b.GetTextElements();
              if (t.Count > 0) title = t[0].Text;
              if (t.Count > 1) { var rest = new StringBuilder(); for (int i = 1; i < t.Count; i++) { if (i > 1) rest.Append(' '); rest.Append(t[i].Text); } body = rest.ToString(); }
            }
          } catch { }
          if (title == null && body == null) continue;
          Send("note {\"id\":" + n.Id + ",\"app\":" + J(app) + ",\"title\":" + J(title) + ",\"body\":" + J(body) + "}");
        }
        seen = now;
        primed = true;
      } catch { }
      // Windows offers no notification event to desktop apps, so this asks. Asking costs CPU in proportion to how often,
      // so it asks every 2 s while someone is at the PC, and every 5 s when they've been away a minute or a full-screen
      // app is in front (toasts don't show then anyway).
      Thread.Sleep(fsActive || IdleMs() > 60000 ? 5000 : 2000);
    }
  }

  // ---------- Windows' Do not disturb ----------
  // Read-only: the shell publishes its quiet-hours profile as a WNF state (0 = off). Gabay never changes it.
  [DllImport("ntdll.dll")] static extern int NtQueryWnfStateData(ref ulong name, IntPtr type, IntPtr scope, out uint stamp, byte[] buf, ref int len);
  static bool WindowsDnd() {
    ulong name = 0xd83063ea3bf1c75UL; // WNF_SHEL_QUIETHOURS_ACTIVE_PROFILE_CHANGED
    var b = new byte[4]; int len = 4; uint stamp;
    return NtQueryWnfStateData(ref name, IntPtr.Zero, IntPtr.Zero, out stamp, b, ref len) == 0 && len >= 4 && BitConverter.ToInt32(b, 0) != 0;
  }

  // ---------- network and hardware ----------
  static bool Virtual(System.Net.NetworkInformation.NetworkInterface n) {
    var d = (n.Description + " " + n.Name).ToLowerInvariant();
    foreach (var w in new[] { "virtual", "vmware", "hyper-v", "vethernet", "tap-", "tunnel", "vpn", "wsl", "docker", "tailscale", "wireguard", "loopback", "bluetooth" })
      if (d.Contains(w)) return true;
    return false;
  }
  /** The link the internet goes through: an up adapter with a default gateway, wired first (Windows prefers it too). */
  static string Net() {
    string best = "offline";
    foreach (var n in System.Net.NetworkInformation.NetworkInterface.GetAllNetworkInterfaces()) {
      try {
        if (n.OperationalStatus != System.Net.NetworkInformation.OperationalStatus.Up || Virtual(n)) continue;
        bool gw = false;
        foreach (var g in n.GetIPProperties().GatewayAddresses) {
          var a = g.Address.ToString();
          if (a != "0.0.0.0" && a != "::") { gw = true; break; }
        }
        if (!gw) continue;
        if (n.NetworkInterfaceType == System.Net.NetworkInformation.NetworkInterfaceType.Wireless80211) best = "wifi";
        else return "ethernet";
      } catch { }
    }
    return best;
  }
  /** What this PC has: a battery (laptops) and a Wi-Fi adapter. Desktops often have neither. */
  static string Hardware() {
    var bs = SystemInformation.PowerStatus.BatteryChargeStatus;
    bool battery = (bs & BatteryChargeStatus.NoSystemBattery) == 0 && bs != BatteryChargeStatus.Unknown;
    bool wifi = false;
    foreach (var n in System.Net.NetworkInformation.NetworkInterface.GetAllNetworkInterfaces())
      try { if (n.NetworkInterfaceType == System.Net.NetworkInformation.NetworkInterfaceType.Wireless80211 && !Virtual(n)) wifi = true; } catch { }
    return "{\"battery\":" + (battery ? "true" : "false") + ",\"wifi\":" + (wifi ? "true" : "false") + "}";
  }

  // ---------- paired Bluetooth devices ----------
  static string Bluetooth() {
    var sb = new StringBuilder("[");
    bool first = true;
    DeviceInformationCollection devs;
    try { devs = W(DeviceInformation.FindAllAsync(BluetoothDevice.GetDeviceSelectorFromPairingState(true))); }
    catch { return "[]"; } // radio off or no adapter
    foreach (var d in devs) {
      bool connected = false;
      try { var b = W(BluetoothDevice.FromIdAsync(d.Id)); connected = b != null && b.ConnectionStatus == BluetoothConnectionStatus.Connected; } catch { }
      if (!first) sb.Append(',');
      first = false;
      sb.Append("{\"name\":").Append(J(d.Name)).Append(",\"connected\":").Append(connected ? "true" : "false").Append('}');
    }
    return sb.Append(']').ToString();
  }
}
`
