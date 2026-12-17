-- macOS e2e driver for @totoodev/nfd (System Events / AppleScript).
--
-- Drives a real NSOpenPanel / NSSavePanel hosted by a node process: finds
-- the dialog window (by our "nfd-e2e" title prefix, across processes — the
-- panel may live in the node process or in "Open and Save Panel Service"),
-- activates it, and performs one action. Also reads the window title and
-- button labels so the suite can verify the panel-localization fix.
--
-- Usage: osascript e2e-macos-drive.applescript <pid> <action> [settleMs]
--   actions: typeA-open typeSub-open selectall-open save-confirm escape
--            snapshot langcheck-<zh|en> cancel
-- stdout = human-readable result; langcheck exits 3 on a language mismatch.
--
-- Requires: System Settings → Privacy & Security → Accessibility for the
-- launching terminal. Every action tries to leave the dialog CLOSED, even
-- when it fails (the escape fallback), so no scenario can hang on screen.

on findDialog(thePid)
  tell application "System Events"
    -- The panel can be hosted by the node process OR by the shared
    -- "Open and Save Panel Service"; search by our title prefix first.
    repeat with p in (every process)
      try
        set pRef to contents of p
        repeat with w in (windows of pRef)
          try
            if (name of w) starts with "nfd-e2e" then
              return {pRef, contents of w}
            end if
          end try
        end repeat
      end try
    end repeat
    try
      set proc to first process whose unix id is thePid
      if (count of windows of proc) > 0 then return {proc, window 1 of proc}
    end try
  end tell
  return missing value
end findDialog

on clickConfirm(theWin)
  tell application "System Events"
    tell theWin
      set btnNames to name of every button
      repeat with n in {"打开", "选取", "Open", "Choose", "保存", "Save"}
        repeat with b in buttons
          if name of b is contents of n then
            click b
            return "clicked " & (name of b)
          end if
        end repeat
      end repeat
      error "no confirm button among: " & (btnNames as text)
    end tell
  end tell
end clickConfirm

on clickCancel(theWin)
  tell application "System Events"
    tell theWin
      set btnNames to name of every button
      repeat with b in buttons
        if (name of b) is "取消" or (name of b) is "Cancel" then
          click b
          return "clicked " & (name of b)
        end if
      end repeat
      error "no cancel button among: " & (btnNames as text)
    end tell
  end tell
end clickCancel

on buttonLabels(theWin)
  tell application "System Events"
    tell theWin
      return name of every button
    end tell
  end tell
end buttonLabels

on run argv
  set thePid to item 1 of argv as integer
  set theAction to item 2 of argv
  set settleMs to item 3 of argv as integer
  set found to missing value
  repeat 32 times
    set found to my findDialog(thePid)
    if found is not missing value then exit repeat
    delay 0.25
  end repeat
  if found is missing value then error "dialog window did not appear"
  set proc to item 1 of found
  set win to item 2 of found
  tell application "System Events"
    set winName to name of win
    set frontmost of proc to true
    delay 0.5
    if frontmost of proc is false then error "failed to activate dialog process"
    delay settleMs / 1000
    try
      if theAction is "escape" then
        key code 53
        return "escaped window: " & winName
      else if theAction is "cancel" then
        return winName & " | " & my clickCancel(win)
      else if theAction is "snapshot" then
        set labels to my buttonLabels(win)
        return "title=" & winName & " buttons=" & (labels as text)
      else if theAction starts with "langcheck-" then
        set expect to text 11 thru -1 of theAction
        set labels to my buttonLabels(win)
        set joined to labels as text
        set hasCn to false
        set hasEn to false
        repeat with l in labels
          if (l as text) is "取消" then set hasCn to true
          if (l as text) is "Cancel" then set hasEn to true
        end repeat
        set ok to false
        if expect is "zh" then
          if hasCn and not hasEn then set ok to true
        else
          if (count of labels) > 0 then set ok to true
        end if
        -- Always dismiss, then report.
        try
          my clickCancel(win)
        on error
          key code 53
        end try
        if ok then
          return "langcheck ok buttons=" & joined
        else
          error "LANGCHECK FAILED expect=" & expect & " buttons=" & joined
        end if
      else if theAction is "typeA-open" then
        keystroke "a"
        delay 0.6
        return winName & " | " & my clickConfirm(win)
      else if theAction is "typeSub-open" then
        keystroke "sub"
        delay 0.6
        return winName & " | " & my clickConfirm(win)
      else if theAction is "selectall-open" then
        keystroke "a" using command down
        delay 0.6
        return winName & " | " & my clickConfirm(win)
      else if theAction is "save-confirm" then
        return winName & " | " & my clickConfirm(win)
      else
        error "unknown action: " & theAction
      end if
    on error errMsg number errNum
      -- 兜底:动作失败也要把面板关掉,绝不留在屏幕上
      key code 53
      error errMsg number errNum
    end try
  end tell
end run
