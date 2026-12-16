# Windows dialog driver for test-e2e-win32.mjs (line-RPC daemon).
#
# Speaks to the real IFileDialog (window class #32770) owned by the node/bun
# test process. Started once; each stdin line is one JSON request, each
# stdout line "JSON:{...}" is the reply. Requests carry an `id` echoed back
# so replies can be correlated.
#
# Actions:
#   wait    {pid, title?, timeoutMs?}  poll until the dialog appears -> state
#   info    {hwnd}                     state of a known dialog
#   alive   {hwnd}                     whether the window still exists
#   items   {hwnd}                     shell list item names (newline-joined)
#   select  {hwnd, names:[..]}         select list items (Select, then AddToSelection)
#   enter   {hwnd, name}               double-click/enter a list item (folder picker)
#   setname {hwnd, text}               set the file-name box (control id 1148)
#   getname {hwnd}                     read the file-name box
#   ok      {hwnd}                     BM_CLICK the confirm button (id 1)
#   cancel  {hwnd}                     BM_CLICK the cancel button (id 2)
#   escape  {hwnd}                     real Escape keystroke (keyboard cancel path)
#   close   {hwnd}                     WM_CLOSE (cleanup fallback)
#
# "state" carries: hwnd, title, exstyle, topmost (WS_EX_TOPMOST), foreground,
# address (breadcrumb text — proves defaultPath), filter (type combo text —
# proves filters), filename (name box text — proves defaultName).

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$WarningPreference = 'SilentlyContinue'
[Console]::InputEncoding = New-Object System.Text.UTF8Encoding($false)
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)

Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes

Add-Type @"
using System;
using System.Runtime.InteropServices;
using System.Text;
using System.Collections.Generic;

public class W {
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)]
  public static extern bool EnumWindows(EnumProc cb, IntPtr l);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)]
  public static extern bool EnumChildWindows(IntPtr parent, EnumProc cb, IntPtr l);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)]
  public static extern int GetWindowTextW(IntPtr h, [MarshalAs(UnmanagedType.LPWStr)] StringBuilder s, int n);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)]
  public static extern int GetClassNameW(IntPtr h, [MarshalAs(UnmanagedType.LPWStr)] StringBuilder s, int n);
  [DllImport("user32.dll")]
  public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")]
  public static extern int GetDlgCtrlID(IntPtr h);
  [DllImport("user32.dll")]
  public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")]
  public static extern bool IsWindow(IntPtr h);
  [DllImport("user32.dll")]
  public static extern int GetWindowLongW(IntPtr h, int idx);
  [DllImport("user32.dll")]
  public static extern IntPtr SendMessageW(IntPtr h, uint msg, IntPtr w, IntPtr l);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)]
  public static extern IntPtr SendMessageW(IntPtr h, uint msg, IntPtr w,
      [MarshalAs(UnmanagedType.LPWStr)] StringBuilder s);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)]
  public static extern IntPtr SendMessageW(IntPtr h, uint msg, IntPtr w, string s);
  [DllImport("user32.dll")]
  public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")]
  public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")]
  public static extern bool AttachThreadInput(uint idAttach, uint idAttachTo, bool attach);
  [DllImport("kernel32.dll")]
  public static extern uint GetCurrentThreadId();
  [DllImport("user32.dll")]
  public static extern void keybd_event(byte vk, byte scan, uint flags, IntPtr extra);
  [DllImport("user32.dll")]
  public static extern bool PostMessageW(IntPtr h, uint msg, IntPtr w, IntPtr l);

  public static string Title(IntPtr h) {
    var sb = new StringBuilder(512);
    GetWindowTextW(h, sb, sb.Capacity);
    return sb.ToString();
  }
  public static string Class(IntPtr h) {
    var sb = new StringBuilder(256);
    GetClassNameW(h, sb, sb.Capacity);
    return sb.ToString();
  }
  // EnumChildWindows is recursive: covers grandchildren too.
  public static List<IntPtr> Children(IntPtr parent) {
    var outList = new List<IntPtr>();
    EnumChildWindows(parent, (h, l) => { outList.Add(h); return true; }, IntPtr.Zero);
    return outList;
  }
  public static List<IntPtr> TopLevelForPid(uint pid) {
    var outList = new List<IntPtr>();
    EnumWindows((h, l) => {
      uint wpid;
      GetWindowThreadProcessId(h, out wpid);
      if (wpid == pid) outList.Add(h);
      return true;
    }, IntPtr.Zero);
    return outList;
  }
  // First descendant with the given control id (and class, when given).
  public static IntPtr FindById(IntPtr parent, int id, string cls) {
    foreach (IntPtr h in Children(parent)) {
      if (GetDlgCtrlID(h) == id && (cls.Length == 0 || Class(h) == cls)) return h;
    }
    return IntPtr.Zero;
  }
  // The name Edit differs per dialog flavor: the open dialogs nest it as
  // id 1148 (ComboBoxEx32 -> ComboBox -> Edit), the save dialog as id 1001
  // (ComboBox -> Edit), the folder picker as id 1152 ("文件夹:" box). Try all.
  public static IntPtr FindNameEdit(IntPtr dialog) {
    IntPtr h = FindById(dialog, 1148, "Edit");
    if (h != IntPtr.Zero) return h;
    h = FindById(dialog, 1001, "Edit");
    if (h != IntPtr.Zero) return h;
    return FindById(dialog, 1152, "Edit");
  }
  // WM_GETTEXT is system-marshaled across processes (works for the name
  // Edit); the GetWindowTextW fallback covers the address toolbar, whose
  // text lives in the cached caption.
  public static string GetText(IntPtr h) {
    if (h == IntPtr.Zero) return "";
    int n = (int)SendMessageW(h, 0x000E, IntPtr.Zero, IntPtr.Zero); // WM_GETTEXTLENGTH
    var sb = new StringBuilder(Math.Max(n + 1, 2));
    SendMessageW(h, 0x000D, (IntPtr)sb.Capacity, sb); // WM_GETTEXT
    if (sb.Length > 0) return sb.ToString();
    return Title(h);
  }
  public static void SetText(IntPtr h, string t) {
    SendMessageW(h, 0x000C, IntPtr.Zero, t); // WM_SETTEXT
  }
  // Same foreground workaround as src/lib.rs win_topmost::force_foreground.
  public static bool Activate(IntPtr h) {
    if (GetForegroundWindow() == h) return true;
    uint fgPid;
    uint fgThread = GetWindowThreadProcessId(GetForegroundWindow(), out fgPid);
    uint thisThread = GetCurrentThreadId();
    bool attached = fgThread != 0 && fgThread != thisThread
        && AttachThreadInput(thisThread, fgThread, true);
    bool ok = SetForegroundWindow(h);
    if (attached) AttachThreadInput(thisThread, fgThread, false);
    return ok;
  }
}
"@

function Parse-Hwnd([string]$s) {
  $hex = "$s" -replace '^0x', ''
  return [IntPtr]([long]::Parse($hex, [System.Globalization.NumberStyles]::HexNumber))
}

function New-State([IntPtr]$h) {
  $ex = [W]::GetWindowLongW($h, -20) # GWL_EXSTYLE
  return @{
    ok         = $true
    hwnd       = ("0x{0:X}" -f $h.ToInt64())
    title      = [W]::Title($h)
    exstyle    = $ex
    topmost    = [bool](($ex -band 0x8) -ne 0) # WS_EX_TOPMOST
    foreground = [bool]([W]::GetForegroundWindow() -eq $h)
    visible    = [bool]([W]::IsWindowVisible($h))
    address    = [W]::GetText([W]::FindById($h, 1001, 'ToolbarWindow32'))
    filter     = ""
    filename   = [W]::GetText([W]::FindNameEdit($h))
  }
}

function Emit($id, $obj) {
  $obj['id'] = $id
  # "JSON:" prefix keeps the wire format unambiguous even if PowerShell
  # writes unrelated output to stdout.
  [Console]::Out.WriteLine('JSON:' + (ConvertTo-Json -InputObject $obj -Compress -Depth 5))
  [Console]::Out.Flush()
}

function Find-Dialog([int]$procId, [string]$wantTitle, [int]$timeoutMs) {
  $deadline = [DateTime]::Now.AddMilliseconds($timeoutMs)
  while ([DateTime]::Now -lt $deadline) {
    foreach ($h in [W]::TopLevelForPid([uint32]$procId)) {
      if ([W]::Class($h) -ne '#32770') { continue }
      if (-not [W]::IsWindowVisible($h)) { continue }
      if ($wantTitle -and [W]::Title($h) -ne $wantTitle) { continue }
      return $h
    }
    Start-Sleep -Milliseconds 150
  }
  return [IntPtr]::Zero
}

function Get-ListItems([IntPtr]$dlg) {
  # Returns a list of @{ name; elem } pairs. A name-keyed hashtable is NOT
  # safe: when the provider is not ready, every item reports an empty name
  # and they all collapse onto one key.
  $root = [System.Windows.Automation.AutomationElement]::FromHandle($dlg)
  $cond = New-Object System.Windows.Automation.PropertyCondition(
    [System.Windows.Automation.AutomationElement]::ControlTypeProperty,
    [System.Windows.Automation.ControlType]::ListItem)
  $found = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, $cond)
  $items = New-Object System.Collections.Generic.List[object]
  foreach ($e in $found) {
    $items.Add(@{ name = "$($e.Current.Name)"; elem = $e })
  }
  return $items
}

# Diagnostic used in error messages: how big is the UIA tree at all?
function Get-TreeSummary([IntPtr]$dlg) {
  try {
    $root = [System.Windows.Automation.AutomationElement]::FromHandle($dlg)
    $all = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants,
      [System.Windows.Automation.Condition]::TrueCondition)
    $names = @($all | Select-Object -First 12 | ForEach-Object {
      "$($_.Current.ControlType.ProgrammaticName -replace 'ControlType\.',''):'$($_.Current.Name)'"
    })
    return "uia total=$($all.Count) [$($names -join ' | ')]"
  } catch {
    return "uia tree unavailable: $($_.Exception.Message)"
  }
}

function Select-Items([IntPtr]$dlg, $want) {
  # The shell list populates asynchronously after the dialog appears —
  # retry until every wanted item is matched by name (case-insensitive,
  # like the Win32 file system). Empty names mean the provider is not
  # ready yet, so they never match and the retry keeps polling.
  $deadline = [DateTime]::Now.AddSeconds(8)
  $items = @()
  $hits = @()
  while ($true) {
    $items = @(Get-ListItems $dlg)
    $hits = @()
    foreach ($n in $want) {
      $hit = $items | Where-Object { $_.name -and ($_.name -ieq $n) } | Select-Object -First 1
      if ($hit) { $hits += $hit }
    }
    if ($hits.Count -eq $want.Count) { break }
    if ([DateTime]::Now -ge $deadline) {
      $have = ($items | ForEach-Object { $_.name }) -join ', '
      throw "list item '$($want -join ', ')' not found (have: $have; $(Get-TreeSummary $dlg))"
    }
    Start-Sleep -Milliseconds 150
  }
  $first = $true
  foreach ($hit in $hits) {
    $pat = $hit.elem.GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern)
    if ($first) { [void]$pat.Select(); $first = $false } else { [void]$pat.AddToSelection() }
  }
}

# The filter combo's current text, e.g. "Text (*.txt;*.md)". Its control id
# differs per dialog flavor (1136 on open dialogs, 0 on the save dialog),
# so scan every ComboBox and keep the one whose text looks like a filter
# (contains a wildcard) — the name box has no '*'.
function Get-FilterText([IntPtr]$dlg) {
  foreach ($h in [W]::Children($dlg)) {
    if ([W]::Class($h) -ne 'ComboBox') { continue }
    $t = [W]::GetText($h)
    if ($t -match '\*\.') { return $t }
  }
  return ""
}

function Invoke-Action($req) {
  $action = "$($req.action)"
  $h = [IntPtr]::Zero
  if ($req.hwnd) { $h = Parse-Hwnd "$($req.hwnd)" }

  switch ($action) {
    'wait' {
      $want = ""
      if ($req.title) { $want = "$($req.title)" }
      $timeoutMs = 15000
      if ($req.timeoutMs) { $timeoutMs = [int]$req.timeoutMs }
      $h = Find-Dialog ([int]$req.pid) $want $timeoutMs
      if ($h -eq [IntPtr]::Zero) { return @{ ok = $false; error = "dialog window did not appear" } }
      $state = New-State $h
      $state['filter'] = Get-FilterText $h
      return $state
    }
    'info' {
      if (-not [W]::IsWindow($h)) { return @{ ok = $false; error = "window gone" } }
      $state = New-State $h
      $state['filter'] = Get-FilterText $h
      return $state
    }
    'alive' { return @{ ok = $true; alive = [bool][W]::IsWindow($h) } }
    'items' {
      $names = @(Get-ListItems $h | ForEach-Object { $_.name })
      # newline-joined to dodge PowerShell's single-element JSON array quirk
      return @{ ok = $true; items = [string]::Join("`n", $names) }
    }
    'select' {
      $want = @()
      foreach ($n in @($req.names)) { $want += "$n" }
      # Name box first: type the name(s) and let the confirm button resolve
      # them — a single name, or the classic quoted multi-select syntax.
      # This is deterministic; the UIA list walk degrades to an empty shell
      # subtree after the first dialog of a daemon's life closes (the shell
      # provider dies mid-call), so it is kept only as a fallback.
      $edit = [W]::FindNameEdit($h)
      if ($edit -ne [IntPtr]::Zero) {
        $text = if ($want.Count -eq 1) {
          $want[0]
        } else {
          ($want | ForEach-Object { '"' + $_ + '"' }) -join ' '
        }
        [W]::SetText($edit, $text)
        Start-Sleep -Milliseconds 150
        return @{ ok = $true; via = 'namebox' }
      }
      try {
        Select-Items $h $want
        return @{ ok = $true; via = 'uia' }
      } catch {
        return @{ ok = $false; error = "$($_.Exception.Message)" }
      }
    }
    'enter' {
      $n = "$($req.name)"
      $deadline = [DateTime]::Now.AddSeconds(8)
      $item = $null
      while ($true) {
        $items = @(Get-ListItems $h)
        $hit = $items | Where-Object { $_.name -and ($_.name -ieq $n) } | Select-Object -First 1
        if ($hit) { $item = $hit.elem; break }
        if ([DateTime]::Now -ge $deadline) {
          $have = ($items | ForEach-Object { $_.name }) -join ', '
          return @{ ok = $false; error = "list item '$n' not found (have: $have)" }
        }
        Start-Sleep -Milliseconds 150
      }
      $pat = $item.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern)
      [void]$pat.Invoke()
      return @{ ok = $true }
    }
    'setname' {
      $edit = [W]::FindNameEdit($h)
      if ($edit -eq [IntPtr]::Zero) { return @{ ok = $false; error = "file-name edit not found" } }
      [W]::SetText($edit, "$($req.text)")
      return @{ ok = $true }
    }
    'getname' {
      $edit = [W]::FindNameEdit($h)
      return @{ ok = $true; text = [W]::GetText($edit) }
    }
    'ok' {
      $btn = [W]::FindById($h, 1, 'Button')
      if ($btn -eq [IntPtr]::Zero) { return @{ ok = $false; error = "confirm button not found" } }
      [void][W]::SendMessageW($btn, 0x00F5, [IntPtr]::Zero, [IntPtr]::Zero) # BM_CLICK
      return @{ ok = $true }
    }
    'cancel' {
      $btn = [W]::FindById($h, 2, 'Button')
      if ($btn -eq [IntPtr]::Zero) { return @{ ok = $false; error = "cancel button not found" } }
      [void][W]::SendMessageW($btn, 0x00F5, [IntPtr]::Zero, [IntPtr]::Zero)
      return @{ ok = $true }
    }
    'escape' {
      # Key input follows the foreground window. Try to make the dialog
      # foreground and send a real keystroke; when the foreground lock
      # refuses (elevated apps etc.), post VK_ESCAPE to the dialog itself —
      # its message loop (IsDialogMessage) turns that into IDCANCEL exactly
      # like a key press. The test asserts the dialog really closed, so a
      # dead path fails loudly instead of passing silently.
      [void][W]::Activate($h)
      Start-Sleep -Milliseconds 150
      if ([W]::GetForegroundWindow() -ne $h) {
        [void][W]::Activate($h)
        Start-Sleep -Milliseconds 150
      }
      if ([W]::GetForegroundWindow() -eq $h) {
        [W]::keybd_event(0x1B, 0, 0, [IntPtr]::Zero)   # VK_ESCAPE down
        [W]::keybd_event(0x1B, 0, 2, [IntPtr]::Zero)   # KEYEVENTF_KEYUP
        return @{ ok = $true; via = 'keybd' }
      }
      [void][W]::PostMessageW($h, 0x0100, [IntPtr]0x1B, [IntPtr]::Zero) # WM_KEYDOWN VK_ESCAPE
      [void][W]::PostMessageW($h, 0x0101, [IntPtr]0x1B, [IntPtr]::Zero) # WM_KEYUP
      return @{ ok = $true; via = 'postmessage' }
    }
    'close' {
      [void][W]::SendMessageW($h, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero) # WM_CLOSE
      return @{ ok = $true }
    }
    default { return @{ ok = $false; error = "unknown action $action" } }
  }
}

# ---- line-RPC main loop ----
while ($true) {
  $line = [Console]::In.ReadLine()
  if ($null -eq $line) { break }
  $line = $line.Trim()
  if ($line -eq '') { continue }
  $id = 0
  try {
    $req = $line | ConvertFrom-Json
    if ($req.id) { $id = $req.id }
    Emit $id (Invoke-Action $req)
  } catch {
    Emit $id @{ ok = $false; error = "$($_.Exception.Message)" }
  }
}
