//! Opt-in real-window acceptance for the three migrated BatteryTray pages.
//!
//! Run in an interactive desktop session with:
//! `cargo test --lib live_uia_exercises_all_three_migrated_pages -- --ignored --nocapture --test-threads=1`
//!
//! Each page gets a new temporary ConfigStore, so this does not read or modify the
//! installed application's configuration. Windows UI Automation is the external
//! client; the test process itself hosts the production `Shell` scene.

use super::{Shell, ID_INTERVAL};
use crate::config::ConfigStore;
use crate::platform::gui::studio::Session;
use ningora::frame;
use serde_json::Value;
use std::fs;
use std::process::{Command, Stdio};

const POWERSHELL_CLIENT: &str = r##"
param([string]$TargetPid,[string]$Mode,[string]$ReadyFile)
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class NativeProbeClose {
    // An IME can create a top-level overlay in the test process. MainWindowHandle
    // may pick that overlay, leaving the actual studio blocked in its message loop.
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string className, string title);
    [DllImport("user32.dll")]
    private static extern uint GetWindowThreadProcessId(IntPtr window, out uint pid);
    public static IntPtr Studio(uint target) {
        IntPtr window = IntPtr.Zero;
        while ((window = FindWindowEx(IntPtr.Zero, window, "BatteryTrayStudioKit", null)) != IntPtr.Zero) {
            uint pid;
            GetWindowThreadProcessId(window, out pid);
            if (pid == target) return window;
        }
        return IntPtr.Zero;
    }
    [DllImport("user32.dll")]
    public static extern bool PostMessage(IntPtr hWnd, uint Msg, IntPtr wParam, IntPtr lParam);
    [DllImport("user32.dll")]
    public static extern bool MoveWindow(IntPtr hWnd, int x, int y, int width, int height, bool repaint);
    [DllImport("user32.dll")]
    public static extern uint GetDpiForWindow(IntPtr hWnd);
    [DllImport("user32.dll")]
    public static extern IntPtr SendMessage(IntPtr hWnd, uint msg, IntPtr wParam, IntPtr lParam);
    [StructLayout(LayoutKind.Sequential)]
    struct NativeRect { public int Left; public int Top; public int Right; public int Bottom; }
    public static IntPtr SendDpiChanged(IntPtr hWnd, uint dpi, int left, int top, int width, int height) {
        NativeRect rect = new NativeRect { Left = left, Top = top, Right = left + width, Bottom = top + height };
        IntPtr memory = Marshal.AllocHGlobal(Marshal.SizeOf(typeof(NativeRect)));
        try {
            Marshal.StructureToPtr(rect, memory, false);
            return SendMessage(hWnd, 0x02E0, new IntPtr((long)((dpi << 16) | dpi)), memory);
        } finally { Marshal.FreeHGlobal(memory); }
    }
}
"@
Add-Type -ReferencedAssemblies UIAutomationClient,UIAutomationTypes -TypeDefinition @"
using System;
using System.Threading;
using System.Runtime.InteropServices;
using System.Windows.Automation;
public static class LiveProbe {
    private static int events = 0;
    private static readonly ManualResetEvent registered = new ManualResetEvent(false);
    private static readonly ManualResetEvent stopping = new ManualResetEvent(false);
    private static Exception failure;
    private static Thread thread;
    public static volatile string Interval;
    public static volatile string Toast;
    public static volatile string LiveName;
    [DllImport("user32.dll")] private static extern bool PeekMessage(out MSG message, IntPtr window, uint minimum, uint maximum, uint remove);
    [DllImport("user32.dll")] private static extern bool TranslateMessage(ref MSG message);
    [DllImport("user32.dll")] private static extern IntPtr DispatchMessage(ref MSG message);
    [StructLayout(LayoutKind.Sequential)] private struct MSG { public IntPtr window; public uint message; public IntPtr wParam; public IntPtr lParam; public uint time; public int x; public int y; }
    public static int Count { get { return Interlocked.CompareExchange(ref events, 0, 0); } }
    private static void OnEvent(object sender, AutomationEventArgs args) {
        var source = ((AutomationElement)sender).Cached;
        if (source.AutomationId != "status-toast") return;
        LiveName = source.Name;
        Interlocked.Increment(ref events);
    }
    private static void OnProperty(object sender, AutomationPropertyChangedEventArgs args) {
        string id = ((AutomationElement)sender).Cached.AutomationId;
        if (id == "input-220" && args.Property == ValuePattern.ValueProperty) Interval = args.NewValue as string;
        if (id == "status-toast" && args.Property == AutomationElement.NameProperty) Toast = args.NewValue as string;
    }
    public static void Start(IntPtr hwnd) {
        thread = new Thread(() => Run(hwnd));
        thread.SetApartmentState(ApartmentState.STA);
        thread.IsBackground = true;
        thread.Start();
        if (!registered.WaitOne(5000)) throw new TimeoutException("UIA event registration timed out");
        if (failure != null) throw new InvalidOperationException("UIA event registration failed", failure);
    }
    private static void Run(IntPtr hwnd) {
        try {
            var root = AutomationElement.FromHandle(hwnd);
            var cache = new CacheRequest();
            cache.Add(AutomationElement.AutomationIdProperty);
            cache.Add(AutomationElement.NameProperty);
            using (cache.Activate()) {
                Automation.AddAutomationEventHandler(AutomationElementIdentifiers.LiveRegionChangedEvent, root, TreeScope.Descendants, OnEvent);
                Automation.AddAutomationPropertyChangedEventHandler(root, TreeScope.Descendants, OnProperty,
                    ValuePattern.ValueProperty, AutomationElement.NameProperty);
            }
            registered.Set();
            MSG message;
            while (!stopping.WaitOne(0)) {
                if (PeekMessage(out message, IntPtr.Zero, 0, 0, 1)) { TranslateMessage(ref message); DispatchMessage(ref message); }
                else { Thread.Sleep(10); }
            }
        } catch (Exception error) {
            failure = error;
            registered.Set();
        } finally {
            Automation.RemoveAllEventHandlers();
        }
    }
    public static void Stop() {
        stopping.Set();
        if (thread != null) thread.Join(2000);
    }
}
"@
$root = $null
$hwnd = [IntPtr]::Zero
try {
    if ($ReadyFile) { [System.IO.File]::WriteAllText($ReadyFile, 'ready') }
    for ($try = 0; $try -lt 150; $try++) {
        $hwnd = [NativeProbeClose]::Studio([uint32]$TargetPid)
        if ($hwnd -ne [IntPtr]::Zero) {
            try {
                $root = [System.Windows.Automation.AutomationElement]::FromHandle($hwnd)
                $button = New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::ControlTypeProperty, [System.Windows.Automation.ControlType]::Button)
                $first = $root.FindFirst([System.Windows.Automation.TreeScope]::Descendants, $button)
                if ($null -ne $first) { break }
            } catch { $root = $null }
        }
        Start-Sleep -Milliseconds 100
    }
    if ($null -eq $root) { throw 'BatteryTray window was not exposed to UIA in time' }
    if ($Mode -eq 'status' -or $Mode -eq 'modal') { [LiveProbe]::Start($hwnd) }
    Write-Output 'WINDOW_FOUND'
    function Find-ById([string]$id) {
        $condition = New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::AutomationIdProperty, $id)
        return $root.FindFirst([System.Windows.Automation.TreeScope]::Descendants, $condition)
    }
    function Find-Button([string]$wanted) {
        $condition = New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::ControlTypeProperty, [System.Windows.Automation.ControlType]::Button)
        $buttons = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, $condition)
        foreach ($button in $buttons) { if ($button.Current.Name -eq $wanted) { return $button } }
        return $null
    }
    function Dump-Nodes([string]$prefix) {
        $nodes = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
        Write-Output ($prefix + ' COUNT=' + $nodes.Count)
        foreach ($node in $nodes) {
            $type = $node.Current.ControlType.ProgrammaticName
            Write-Output ($prefix + ' NODE id=' + $node.Current.AutomationId + ' type=' + $type + ' enabled=' + $node.Current.IsEnabled + ' offscreen=' + $node.Current.IsOffscreen)
        }
    }
    function Print-Rect([string]$prefix, $node) {
        $rect = $node.Current.BoundingRectangle
        Write-Output ($prefix + ' left=' + [int]$rect.Left + ' top=' + [int]$rect.Top + ' right=' + [int]$rect.Right + ' bottom=' + [int]$rect.Bottom + ' width=' + [int]$rect.Width + ' height=' + [int]$rect.Height)
    }
    function Check-Status([string]$expectedName) {
        $status = Find-ById 'status-toast'
        if ($null -eq $status) { throw 'status-toast was missing from the visible tree' }
        $type = $status.Current.ControlType.ProgrammaticName
        $name = $status.Current.Name
        $live = $null
        $liveError = ''
        try { $live = $status.GetCurrentPropertyValue([System.Windows.Automation.AutomationElementIdentifiers]::LiveSettingProperty) } catch { $liveError = $_.Exception.Message }
        if ($live -is [System.Exception] -or $live -is [System.Management.Automation.ErrorRecord]) { $liveError = $live.ToString(); $live = $null }
        $focusable = $status.Current.IsKeyboardFocusable
        [Console]::Out.WriteLine('STATUS_NAME=' + $name)
        [Console]::Out.WriteLine('STATUS_TYPE=' + $type)
        if ($liveError) { [Console]::Out.WriteLine('STATUS_LIVE_ERROR=' + $liveError) } else { [Console]::Out.WriteLine('STATUS_LIVE=' + $live) }
        [Console]::Out.WriteLine('STATUS_FOCUSABLE=' + $focusable)
        if ($type -ne 'ControlType.StatusBar') { throw ('wrong status control type: ' + $type) }
        if ($name -ne $expectedName) { throw ('wrong status text: ' + $name) }
        if (-not $status.Current.IsEnabled) { throw 'visible status was not enabled' }
        if ($focusable) { throw 'status should not enter the keyboard focus order' }
        if (-not $liveError -and [int]$live -ne 1) { throw ('status was not polite: ' + $live) }
        return $status
    }
    Dump-Nodes 'BEFORE'
    if ($Mode -eq 'unread') {
        $dialog = Find-ById 'dialog-save-unread'
        if ($null -eq $dialog -or $dialog.Current.Name -ne '试读未通过') { throw 'missing unread confirmation' }
        if (-not $dialog.GetCurrentPattern([System.Windows.Automation.WindowPattern]::Pattern).Current.IsModal) { throw 'unread dialog was not modal' }
        $actions = [ordered]@{'dialog-retry'='再次试读'; 'dialog-confirm'='停用保存'; 'dialog-cancel'='取消'}
        foreach ($id in $actions.Keys) {
            $button = Find-ById $id
            if ($null -eq $button -or $button.Current.Name -ne $actions[$id] -or -not $button.Current.IsEnabled) { throw "wrong unread action $id" }
            $button.SetFocus()
            for ($i = 0; $i -lt 40 -and -not $button.Current.HasKeyboardFocus; $i++) { Start-Sleep -Milliseconds 50 }
            if (-not $button.Current.HasKeyboardFocus) { throw "missing focus on $id" }
            Write-Output ('UNREAD_FOCUS=' + $id)
        }
        # Only Cancel may be invoked. Never retry a device read or force a save.
        $cancel = Find-ById 'dialog-cancel'
        if ($cancel.Current.Name -ne '取消') { throw 'missing safe cancel action' }
        $cancel.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
        for ($i = 0; $i -lt 40 -and $null -eq (Find-ById 'name-input'); $i++) { Start-Sleep -Milliseconds 50 }
        $name = Find-ById 'name-input'
        if ($name.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern).Current.Value -ne 'Probe') { throw 'lost draft after cancel' }
        Dump-Nodes 'UNREAD_CLOSED'
    } elseif ($Mode -eq 'modal') {
        if ($null -ne (Find-ById 'status-toast')) { throw 'background toast leaked into the modal-only tree' }
        $dialog = Find-ById 'dialog-update'
        if ($null -eq $dialog) { throw 'dialog-update was missing from the real UIA tree' }
        # AccessKit's Windows provider surfaces the modal role as a Window; the
        # standard WindowPattern IsModal below is the platform's modal contract.
        if ($dialog.Current.ControlType -ne [System.Windows.Automation.ControlType]::Window) { throw 'update root was not a UIA Window' }
        if ($dialog.Current.Name -ne '发现新版本') { throw ('wrong dialog name: ' + $dialog.Current.Name) }
        $window = $dialog.GetCurrentPattern([System.Windows.Automation.WindowPattern]::Pattern)
        $isModal = $window.Current.IsModal
        [Console]::Out.WriteLine('DIALOG_MODAL=' + $isModal)
        if (-not $isModal) { throw 'UIA WindowPattern did not report the dialog as modal' }
        if ($null -ne (Find-ById 'input-220')) { throw 'covered Settings input remained in the modal UIA tree' }
        if ($null -ne (Find-ById 'nav-settings')) { throw 'covered Settings rail item remained in the modal UIA tree' }
        $cancel = Find-ById 'dialog-cancel'
        $confirm = Find-ById 'dialog-confirm'
        if ($null -eq $cancel -or $null -eq $confirm) { throw 'modal action buttons were missing' }
        if ($cancel.Current.Name -ne '取消' -or $confirm.Current.Name -ne '确定') { throw 'modal action names did not match the painted captions' }
        if ($cancel.Current.ControlType -ne [System.Windows.Automation.ControlType]::Button -or $confirm.Current.ControlType -ne [System.Windows.Automation.ControlType]::Button) { throw 'modal actions were not UIA Buttons' }
        $confirm.SetFocus()
        Start-Sleep -Milliseconds 700
        $confirm = Find-ById 'dialog-confirm'
        $gotFocus = $confirm.Current.HasKeyboardFocus
        [Console]::Out.WriteLine('FOCUS_CONFIRM=' + $gotFocus)
        if (-not $gotFocus) { throw 'UIA Focus on the confirm action did not update keyboard focus' }
        $cancel.SetFocus()
        Start-Sleep -Milliseconds 700
        $cancel = Find-ById 'dialog-cancel'
        $gotFocus = $cancel.Current.HasKeyboardFocus
        [Console]::Out.WriteLine('FOCUS_CANCEL=' + $gotFocus)
        if (-not $gotFocus) { throw 'UIA Focus on the cancel action did not update keyboard focus' }
        $cancel.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
        Start-Sleep -Milliseconds 1200
        if ($null -eq (Find-ById 'input-220')) { throw 'cancelling did not restore the covered Settings page' }
        if ($null -eq (Find-ById 'nav-settings')) { throw 'cancelling did not restore the navigation tabs' }
        [void](Check-Status '模态期间的背景状态')
        Write-Output ('STATUS_EVENTS_AFTER_MODAL=' + [LiveProbe]::Count)
        if ([LiveProbe]::Count -lt 1) { throw 'restoring the polite status did not raise LiveRegionChanged' }
        Dump-Nodes 'MODAL_CLOSED'
    } elseif ($Mode -eq 'devices') {
        $add = Find-ById 'devices-empty-add'
        if ($null -eq $add) { throw 'devices-empty-add was missing' }
        $invoke = $add.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern)
        $invoke.Invoke()
        Start-Sleep -Milliseconds 1000
        Dump-Nodes 'AFTER'
    } elseif ($Mode -eq 'settings') {
        $input = Find-ById 'input-220'
        if ($null -eq $input) { throw 'input-220 was missing' }
        $value = $input.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern)
        Write-Output ('INTERVAL_BEFORE=' + $value.Current.Value)
        $value.SetValue('90')
        Start-Sleep -Milliseconds 800
        $input = Find-ById 'input-220'
        $value = $input.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern)
        Write-Output ('INTERVAL_EDIT=' + $value.Current.Value)
        $apply = Find-ById 'apply-220'
        if ($null -eq $apply) { throw 'apply-220 was missing' }
        $invoke = $apply.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern)
        $invoke.Invoke()
        Start-Sleep -Milliseconds 1200
        Write-Output 'INTERVAL_APPLIED'
    } elseif ($Mode -eq 'compact') {
        $bounds = $root.Current.BoundingRectangle
        Write-Output ('WINDOW_BEFORE=' + [int]$bounds.Width + 'x' + [int]$bounds.Height)
        $moved = [NativeProbeClose]::MoveWindow($hwnd, [int]$bounds.Left, [int]$bounds.Top, 840, 560, $true)
        Start-Sleep -Milliseconds 1200
        $bounds = $root.Current.BoundingRectangle
        Write-Output ('WINDOW_AFTER=' + [int]$bounds.Width + 'x' + [int]$bounds.Height + ' moved=' + $moved)
        Print-Rect 'WINDOW_AFTER_RECT' $root
        $check = Find-ById 'check-update'
        if ($null -eq $check) { throw 'check-update was missing after resizing' }
        Print-Rect 'CHECK_BEFORE' $check
        Write-Output ('CHECK_FOCUS_BEFORE=' + $check.Current.HasKeyboardFocus)
        $check.SetFocus()
        Start-Sleep -Milliseconds 1200
        $check = Find-ById 'check-update'
        Print-Rect 'CHECK_AFTER' $check
        Write-Output ('CHECK_FOCUS_AFTER=' + $check.Current.HasKeyboardFocus)
        Dump-Nodes 'COMPACT'
    } elseif ($Mode -eq 'rail') {
        function Check-Rail([string]$id, [string]$name, [bool]$selected) {
            $node = Find-ById $id
            if ($null -eq $node) { throw ($id + ' was missing from the UIA tree') }
            if ($node.Current.ControlType -ne [System.Windows.Automation.ControlType]::TabItem) { throw ($id + ' was not a TabItem') }
            if (-not $node.Current.IsEnabled -or -not $node.Current.IsKeyboardFocusable) { throw ($id + ' was not enabled/focusable') }
            if ($node.Current.Name -ne $name) { throw ($id + ' had the wrong accessible name: ' + $node.Current.Name) }
            $selection = $node.GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern)
            $actual = $selection.Current.IsSelected
            [Console]::Out.WriteLine($id.ToUpper().Replace('-', '_') + '_SELECTED=' + $actual)
            if ($actual -ne $selected) { throw ($id + ' selection state was wrong: ' + $actual) }
        }
        Check-Rail 'nav-devices' '设备' $true
        Check-Rail 'nav-connect' '接入' $false
        Check-Rail 'nav-settings' '设置' $false
        $settingsNav = Find-ById 'nav-settings'
        $settingsNav.SetFocus()
        Start-Sleep -Milliseconds 700
        $settingsNav = Find-ById 'nav-settings'
        Write-Output ('NAV_FOCUS=' + $settingsNav.Current.HasKeyboardFocus)
        $settingsNav.GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern).Select()
        Start-Sleep -Milliseconds 1200
        if ($null -eq (Find-ById 'input-220')) { throw 'Selecting nav-settings did not expose Settings' }
        Check-Rail 'nav-connect' '接入' $false
        $connectNav = Find-ById 'nav-connect'
        Dump-Nodes 'NAV_SETTINGS'
        $connectNav.GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern).Select()
        Start-Sleep -Milliseconds 1200
        if ($null -eq (Find-ById 'new-device')) { throw 'Selecting nav-connect did not expose Connect' }
        Check-Rail 'nav-devices' '设备' $false
        $deviceNav = Find-ById 'nav-devices'
        Dump-Nodes 'NAV_CONNECT'
        $deviceNav.GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern).Select()
        Start-Sleep -Milliseconds 1200
        if ($null -eq (Find-ById 'devices-empty-add')) { throw 'Selecting nav-devices did not expose Devices' }
        Check-Rail 'nav-devices' '设备' $true
        Dump-Nodes 'NAV_DEVICES'
    } elseif ($Mode -eq 'status') {
        # The external client has already queried the base Settings tree.
        # Now drive the real ValuePattern and Apply button so the toast is
        # added only after UIA activation, as with a screen reader already running.
        if ($null -ne (Find-ById 'status-toast')) { throw 'status was visible before the test action' }
        $input = Find-ById 'input-220'
        if ($null -eq $input) { throw 'input-220 was missing before setting interval' }
        $input.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern).SetValue('90')
        for ($i = 0; $i -lt 40 -and [LiveProbe]::Interval -ne '90'; $i++) { Start-Sleep -Milliseconds 50 }
        Write-Output ('VALUE_EVENT=' + [LiveProbe]::Interval)
        $apply = Find-ById 'apply-220'
        if ($null -eq $apply) { throw 'apply-220 was missing before setting interval' }
        $apply.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
        $status = $null
        for ($try = 0; $try -lt 40; $try++) {
            Start-Sleep -Milliseconds 100
            $status = Find-ById 'status-toast'
            if ($null -ne $status) { break }
        }
        if ($null -eq $status) { throw 'applying the interval did not show a toast' }
        $status = Check-Status '间隔已改为 90 秒。'
        for ($i = 0; $i -lt 30 -and [LiveProbe]::Count -lt 1; $i++) { Start-Sleep -Milliseconds 50 }
        Write-Output ('LIVE_NAME_FIRST=' + [LiveProbe]::LiveName)
        Write-Output ('STATUS_EVENTS=' + [LiveProbe]::Count)
        if ([LiveProbe]::Count -lt 1) { throw 'showing the polite status did not raise LiveRegionChanged' }
        Print-Rect 'STATUS_RECT' $status
        if ($null -eq (Find-ById 'input-220')) { throw 'background settings disappeared while showing a status' }
        # Change the existing live node in place, while the first toast is visible.
        $initialEvents = [LiveProbe]::Count
        $input.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern).SetValue('120')
        for ($i = 0; $i -lt 30 -and [LiveProbe]::Interval -ne '120'; $i++) { Start-Sleep -Milliseconds 50 }
        if ([LiveProbe]::Interval -ne '120') { throw 'missing Value event for the second edit' }
        Write-Output ('VALUE_EVENT_UPDATED=' + [LiveProbe]::Interval)
        if ($null -eq (Find-ById 'status-toast')) { throw 'first toast expired before replacement' }
        $apply.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
        for ($i = 0; $i -lt 40 -and [LiveProbe]::Count -le $initialEvents; $i++) {
            Start-Sleep -Milliseconds 50
        }
        Write-Output ('LIVE_NAME_UPDATED=' + [LiveProbe]::LiveName)
        Write-Output ('STATUS_EVENTS_UPDATED=' + [LiveProbe]::Count)
        [void](Check-Status '间隔已改为 120 秒。')
        $gone = $false
        for ($try = 0; $try -lt 100; $try++) {
            Start-Sleep -Milliseconds 100
            if ($null -eq (Find-ById 'status-toast')) { $gone = $true; break }
        }
        Write-Output ('STATUS_EXPIRED=' + $gone)
        if (-not $gone) { throw 'expired status remained in the real UIA tree' }
        if ($null -eq (Find-ById 'input-220')) { throw 'settings disappeared after status expiry' }
        Write-Output ('STATUS_EVENTS_AFTER_EXPIRY=' + [LiveProbe]::Count)
        # NameProperty is separate from the cached name on LiveRegionChanged.
        # Some managed clients deliver only the latter for a live status.
        Write-Output ('NAME_EVENT=' + [LiveProbe]::Toast)
    } elseif ($Mode -eq 'scale') {
        $originalDpi = [int][NativeProbeClose]::GetDpiForWindow($hwnd)
        $bounds = $root.Current.BoundingRectangle
        if ($originalDpi -eq 0) { throw 'GetDpiForWindow returned zero' }
        Write-Output ('DPI_START dpi=' + $originalDpi + ' width=' + [int]$bounds.Width + ' height=' + [int]$bounds.Height)
        $initialField = Find-ById 'input-220'
        if ($null -eq $initialField) { throw 'input-220 was missing before DPI change' }
        Print-Rect 'DPI_START_FIELD' $initialField
        $targetDpi = 96
        if ($originalDpi -eq 96) { $targetDpi = 144 }
        $width = [int]([Math]::Round($bounds.Width * $targetDpi / $originalDpi))
        $height = [int]([Math]::Round($bounds.Height * $targetDpi / $originalDpi))
        Write-Output ('DPI_W_REQUEST dpi=' + $targetDpi + ' width=' + $width + ' height=' + $height)
        [void][NativeProbeClose]::SendDpiChanged($hwnd, [uint32]$targetDpi, 0, 0, $width, $height)
        Start-Sleep -Milliseconds 1400
        Print-Rect 'DPI_CHANGED_WINDOW' $root
        $field = Find-ById 'input-220'
        if ($null -eq $field) { throw 'input-220 was missing after DPI change' }
        Print-Rect 'DPI_CHANGED_FIELD' $field
        $toggledValue = $field.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern)
        Write-Output ('DPI_CHANGED_VALUE=' + $toggledValue.Current.Value)
        [void][NativeProbeClose]::SendDpiChanged($hwnd, [uint32]$originalDpi, [int]$bounds.Left, [int]$bounds.Top, [int]$bounds.Width, [int]$bounds.Height)
        Start-Sleep -Milliseconds 1400
        Print-Rect 'DPI_RESTORED_WINDOW' $root
        $field = Find-ById 'input-220'
        if ($null -eq $field) { throw 'input-220 was missing after DPI restore' }
        Print-Rect 'DPI_RESTORED_FIELD' $field
        $toggledValue = $field.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern)
        Write-Output ('DPI_RESTORED_VALUE=' + $toggledValue.Current.Value)
        Dump-Nodes 'DPI_RESTORED'
    } elseif ($Mode -eq 'wizard') {
        $json = Find-Button 'JSON 导入'
        if ($null -eq $json) { throw 'JSON import button was missing' }
        $json.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
        Start-Sleep -Milliseconds 1000
        Dump-Nodes 'STEP2'
        $reference = Find-ById 'reference-input'
        if ($null -eq $reference) { throw 'missing reference input' }
        $reference.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern).SetValue('75')
        Start-Sleep -Milliseconds 300
        $protocol = Find-ById 'protocol-input'
        if ($null -eq $protocol) { throw 'protocol-input was missing after choosing JSON import' }
        $value = $protocol.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern)
        $value.SetValue('{"name":"Probe"}')
        Start-Sleep -Milliseconds 900
        $protocol = Find-ById 'protocol-input'
        $value = $protocol.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern)
        if ($value.Current.Value -eq '{"name":"Probe"}') { Write-Output 'PROTOCOL_EDIT=OK' } else { Write-Output ('PROTOCOL_EDIT=' + $value.Current.Value) }
        $next = Find-Button '下一步'
        if ($null -eq $next) { throw 'Next button was missing on protocol step' }
        $next.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
        Start-Sleep -Milliseconds 1200
        Dump-Nodes 'STEP3'
        $name = Find-ById 'name-input'
        if ($null -eq $name) { throw 'name-input was missing after Next' }
        $value = $name.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern)
        Write-Output ('NAME_ADOPTED=' + $value.Current.Value)
        $value.SetValue('Probe UI')
        Start-Sleep -Milliseconds 900
        $name = Find-ById 'name-input'
        $value = $name.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern)
        Write-Output ('NAME_EDIT=' + $value.Current.Value)
        $toggle = Find-ById 'form-enabled'
        if ($null -eq $toggle) { throw 'form-enabled was missing on identity step' }
        $toggled = $toggle.GetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern)
        Write-Output ('TOGGLE_BEFORE=' + $toggled.Current.ToggleState)
        $toggled.Toggle()
        Start-Sleep -Milliseconds 900
        $toggle = Find-ById 'form-enabled'
        $toggled = $toggle.GetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern)
        Write-Output ('TOGGLE_AFTER=' + $toggled.Current.ToggleState)
        $back = Find-Button '上一步'
        if ($null -eq $back) { throw 'Back button was missing on identity step' }
        $back.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
        Start-Sleep -Milliseconds 1000
        Dump-Nodes 'STEP2_AGAIN'
        $reference = Find-ById 'reference-input'
        $referenceValue = $reference.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern)
        Write-Output ('REFERENCE_RETAINED=' + $referenceValue.Current.Value)
        $protocol = Find-ById 'protocol-input'
        if ($null -eq $protocol) { throw 'protocol-input was missing after Back' }
        $value = $protocol.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern)
        Write-Output ('PROTOCOL_RETAINED=' + $value.Current.Value)
    }
} finally {
    if ($Mode -eq 'status' -or $Mode -eq 'modal') { [LiveProbe]::Stop() }
    if ($hwnd -ne [IntPtr]::Zero) { [void][NativeProbeClose]::PostMessage($hwnd, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero) }
}
"##;

/// Host one production Shell for a temporary profile, with an external UIA
/// client driving that real top-level window. The caller owns the returned
/// temporary directory so persistence can be inspected after the window closes.
fn probe(page: &str, mode: &str) -> Option<(tempfile::TempDir, String)> {
    let directory = tempfile::tempdir().ok()?;
    let script = directory.path().join("uia-client.ps1");
    // Windows PowerShell 5.1 reads BOM-less scripts in the ANSI code page; the
    // wizard client looks up Chinese button labels, so mark the UTF-8 explicitly.
    let mut client = vec![0xEF, 0xBB, 0xBF];
    client.extend_from_slice(POWERSHELL_CLIENT.as_bytes());
    fs::write(&script, client).ok()?;
    let store = ConfigStore::new(directory.path().to_path_buf());
    let session = Session::open(page, None, store);
    let ready = directory.path().join("uia-ready.flag");
    let mut command = Command::new("powershell.exe");
    command
        .args(["-NoProfile", "-NonInteractive", "-STA", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .arg(std::process::id().to_string())
        .arg(mode)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command.arg(&ready);
    let mut client = command.spawn().ok()?;
    {
        // Wait until the external client has initialized. Registration is scoped
        // to this window once it exists. If startup fails, return before entering
        // the blocking scene loop instead of leaving an isolated window open.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut registered = false;
        loop {
            if ready.is_file() {
                registered = true;
                break;
            }
            if client.try_wait().ok().flatten().is_some() || std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if !registered {
            let _kill_status = client.kill();
            let early = client.wait_with_output().ok();
            let stdout = early
                .as_ref()
                .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
                .unwrap_or_default();
            let stderr = early
                .as_ref()
                .map(|out| String::from_utf8_lossy(&out.stderr).into_owned())
                .unwrap_or_default();
            eprintln!("LIVE UIA client handshake failed\n--- client stdout ---\n{stdout}--- client stderr ---\n{stderr}");
            return None;
        }
    }
    // This is the same Scene/entry the studio uses. It returns when our
    // isolated UIA client posts WM_CLOSE in its finally block.
    let mut shell = Shell::new(session);
    if mode == "modal" {
        // Deterministic host-owned dialog state for the real-window check.
        // Cancelling it never downloads or changes the temporary configuration.
        shell.update.tag = "v9.0.0-probe".to_owned();

        shell.update.body = "模态对话框实窗验证\n本段不会下载或安装更新。".to_owned();
        shell.open_dialog(super::DialogKind::Update);
        shell.show_toast("模态期间的背景状态", std::time::Duration::from_secs(30));
    } else if mode == "unread" {
        // UI-only fixture: no device, pending save, protocol or worker.
        shell.step = 3;
        shell.draft.name = "Probe".to_owned();
        shell.open_dialog(super::DialogKind::SaveUnread);
    }
    // status mode starts without a toast: the external client triggers Apply.
    let run = frame::run_scene(Box::new(shell));
    let output = client.wait_with_output().ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    eprintln!("LIVE UIA {page}\n--- client stdout ---\n{stdout}--- client stderr ---\n{stderr}");
    let run_error = run.err().map(|error| error.to_string()).unwrap_or_default();
    assert!(run_error.is_empty(), "{page} scene failed: {run_error}");
    assert!(output.status.success(), "{page} UIA client failed: {stderr}");
    Some((directory, stdout))
}

#[test]
#[ignore = "interactive desktop: opens the real product window and drives Windows UI Automation"]
fn live_uia_exercises_all_three_migrated_pages() -> Result<(), Box<dyn std::error::Error>> {
    let missing = || std::io::Error::other("temporary profile, PowerShell client, or output unavailable");
    let (devices_dir, devices) = probe("devices", "devices").ok_or_else(missing)?;
    assert!(devices.contains("WINDOW_FOUND"), "{devices}");
    assert!(
        devices.contains("BEFORE NODE id=devices-empty-add type=ControlType.Button enabled=True"),
        "migrated empty Devices action is absent: {devices}"
    );
    let after_devices = devices
        .split_once("AFTER COUNT=")
        .map(|(_, nodes)| nodes)
        .ok_or_else(missing)?;
    assert!(
        after_devices.contains("NODE id=new-device type=ControlType.Button enabled=True"),
        "Invoke on 接入一台 did not switch the real window to Connect: {devices}"
    );

    let (settings_dir, settings) = probe("settings", "settings").ok_or_else(missing)?;
    assert!(settings.contains("WINDOW_FOUND"), "{settings}");
    for key in [
        format!("input-{ID_INTERVAL}"),
        format!("apply-{ID_INTERVAL}"),
        "toggle-224".to_owned(),
        "toggle-225".to_owned(),
    ] {
        assert!(
            settings
                .lines()
                .any(|line| line.contains(&format!("NODE id={key} ")) && line.contains("enabled=True")),
            "Settings control {key} is missing or disabled: {settings}"
        );
    }
    assert!(settings.contains("INTERVAL_BEFORE=60"), "{settings}");
    assert!(settings.contains("INTERVAL_EDIT=90"), "{settings}");
    assert!(settings.contains("INTERVAL_APPLIED"), "{settings}");
    let store = ConfigStore::new(settings_dir.path().to_path_buf());
    let config = store.load();
    assert_eq!(config.get("interval").and_then(Value::as_u64), Some(90));

    let (_compact_dir, compact) = probe("settings", "compact").ok_or_else(missing)?;
    let window = field(&compact, "WINDOW_AFTER=").ok_or_else(missing)?;
    let (width, height) = window
        .split_once('x')
        .and_then(|(left, right)| Some((left.parse::<i32>().ok()?, right.split(' ').next()?.parse::<i32>().ok()?)))
        .ok_or_else(missing)?;
    assert!(width >= 880 && height >= 640, "window did not clamp at least to its 880x640 DIP minimum: {compact}");
    assert!(window.ends_with("moved=True"), "window resize failed: {compact}");
    assert!(compact.contains("CHECK_FOCUS_BEFORE=False"), "{compact}");
    assert!(compact.contains("CHECK_FOCUS_AFTER=True"), "{compact}");
    let check_before = field(&compact, "CHECK_BEFORE ").ok_or_else(missing)?;
    let check_after = field(&compact, "CHECK_AFTER ").ok_or_else(missing)?;
    let before_top = rect_coordinate(check_before, "top=").ok_or_else(missing)?;
    let after_top = rect_coordinate(check_after, "top=").ok_or_else(missing)?;
    assert!(
        after_top < before_top,
        "UIA focus did not scroll the clipped bottom action upward: before={before_top} after={after_top}\n{compact}"
    );
    let window_rect = field(&compact, "WINDOW_AFTER_RECT ").ok_or_else(missing)?;
    let window_bottom = rect_coordinate(window_rect, "bottom=").ok_or_else(missing)?;
    let after_bottom = rect_coordinate(check_after, "bottom=").ok_or_else(missing)?;
    assert!(
        after_bottom <= window_bottom,
        "focused action lies outside the compact window: after={after_bottom} window={window_bottom}\n{compact}"
    );
    assert!(compact.contains("COMPACT NODE id=check-update type=ControlType.Button enabled=True"), "{compact}");

    // A screen-reader-shaped path: UIA SelectionItem.Select alone (no pointer or shortcut)
    // moves between all three pages and updates semantic selection.
    let (_rail_dir, rail) = probe("devices", "rail").ok_or_else(missing)?;
    for expected in [
        "WINDOW_FOUND",
        "NAV_DEVICES_SELECTED=True",
        "NAV_CONNECT_SELECTED=False",
        "NAV_SETTINGS_SELECTED=False",
        "NAV_FOCUS=True",
        "NAV_SETTINGS NODE id=input-220 type=ControlType.Edit enabled=True",
        "NAV_CONNECT NODE id=new-device type=ControlType.Button enabled=True",
        "NAV_DEVICES NODE id=devices-empty-add type=ControlType.Button enabled=True",
    ] {
        assert!(rail.contains(expected), "real rail semantics missed {expected}: {rail}");
    }
    for id in ["nav-devices", "nav-connect", "nav-settings"] {
        assert!(
            rail.contains(&format!("BEFORE NODE id={id} type=ControlType.TabItem enabled=True")),
            "rail item {id} was not in the initial tree: {rail}"
        );
        assert!(
            rail.contains(&format!("NAV_DEVICES NODE id={id} type=ControlType.TabItem enabled=True")),
            "rail item {id} was not in the final tree: {rail}"
        );
    }

    // The external client observes a production transient toast through UIA:
    // StatusBar type and a real LiveRegionChanged after Apply, then automatic
    // withdrawal after expiry without covering Settings. Some clients/providers
    // do not expose LiveSetting as a readable property; the host snapshot's
    // polite metadata is covered separately by the library/host unit tests.
    let (status_dir, status) = probe("settings", "status").ok_or_else(missing)?;
    for expected in [
        "WINDOW_FOUND",
        "STATUS_NAME=间隔已改为 90 秒。",
        "VALUE_EVENT=90",
        "VALUE_EVENT_UPDATED=120",
        "LIVE_NAME_FIRST=间隔已改为 90 秒。",
        "LIVE_NAME_UPDATED=间隔已改为 120 秒。",
        "STATUS_TYPE=ControlType.StatusBar",
        "STATUS_FOCUSABLE=False",
        "STATUS_EXPIRED=True",
    ] {
        assert!(status.contains(expected), "real status UIA check missed {expected}: {status}");
    }
    assert!(
        status.contains("STATUS_LIVE=1") || status.contains("STATUS_LIVE_ERROR="),
        "LiveSetting was neither readable nor diagnosed: {status}"
    );
    let raised = field(&status, "STATUS_EVENTS=")
        .and_then(|value| value.parse::<u32>().ok())
        .ok_or_else(missing)?;
    let updated = field(&status, "STATUS_EVENTS_UPDATED=")
        .and_then(|value| value.parse::<u32>().ok())
        .ok_or_else(missing)?;
    let after_expiry = field(&status, "STATUS_EVENTS_AFTER_EXPIRY=")
        .and_then(|value| value.parse::<u32>().ok())
        .ok_or_else(missing)?;
    assert!(raised >= 1, "showing polite status did not raise a live event: {status}");
    assert!(updated > raised, "renaming the visible status did not raise a live event: {status}");
    assert_eq!(updated, after_expiry, "withdrawing the expired status raised another event: {status}");
    let applied = ConfigStore::new(status_dir.path().to_path_buf()).load();
    assert_eq!(applied.get("interval").and_then(Value::as_u64), Some(120));

    // Assistive-technology-shaped modal check: the real UIA WindowPattern
    // reports modal, only dialog actions exist, Focus changes the actual
    // focused UIA button, and Invoke on Cancel restores the Settings tree.
    let (_modal_dir, modal) = probe("settings", "modal").ok_or_else(missing)?;
    for expected in [
        "WINDOW_FOUND",
        "DIALOG_MODAL=True",
        "FOCUS_CONFIRM=True",
        "FOCUS_CANCEL=True",
        "STATUS_NAME=模态期间的背景状态",
        "STATUS_TYPE=ControlType.StatusBar",
        "STATUS_FOCUSABLE=False",
        "MODAL_CLOSED NODE id=input-220 type=ControlType.Edit enabled=True",
        "MODAL_CLOSED NODE id=nav-settings type=ControlType.TabItem enabled=True",
        "MODAL_CLOSED NODE id=nav-devices type=ControlType.TabItem enabled=True",
        "MODAL_CLOSED NODE id=nav-connect type=ControlType.TabItem enabled=True",
    ] {
        assert!(modal.contains(expected), "real modal UIA check missed {expected}: {modal}");
    }
    assert!(!modal.contains("BEFORE NODE id=input-220"), "covered input was exposed before cancel: {modal}");
    assert!(!modal.contains("BEFORE NODE id=nav-settings"), "covered rail was exposed before cancel: {modal}");
    assert!(!modal.contains("BEFORE NODE id=status-toast"), "covered background toast was exposed during the modal: {modal}");
    assert!(
        modal.contains("MODAL_CLOSED NODE id=status-toast type=ControlType.StatusBar enabled=True"),
        "closed modal omitted the restored background status: {modal}"
    );
    let restored_events = field(&modal, "STATUS_EVENTS_AFTER_MODAL=")
        .and_then(|value| value.parse::<u32>().ok())
        .ok_or_else(missing)?;
    assert!(restored_events >= 1, "closing the modal did not announce the restored polite status: {modal}");

    let (unread_dir, unread) = probe("connect", "unread").ok_or_else(missing)?;
    assert_eq!(field(&unread, "BEFORE COUNT="), Some("4"), "background leaked: {unread}");
    for id in ["dialog-cancel", "dialog-retry", "dialog-confirm"] {
        assert!(unread.contains(&format!("BEFORE NODE id={id} type=ControlType.Button enabled=True")), "{unread}");
        assert!(unread.contains(&format!("UNREAD_FOCUS={id}")), "{unread}");
    }
    assert!(!unread.contains("UNREAD_CLOSED NODE id=dialog-"), "{unread}");
    assert!(unread.contains("UNREAD_CLOSED NODE id=nav-connect type=ControlType.TabItem"), "{unread}");
    assert!(unread.contains("UNREAD_CLOSED NODE id=name-input type=ControlType.Edit"), "{unread}");
    assert!(!unread_dir.path().join("config.json").exists(), "cancel unexpectedly wrote a configuration");

    let (_wizard_dir, wizard) = probe("connect", "wizard").ok_or_else(missing)?;
    for expected in [
        "STEP2 NODE id=protocol-input type=ControlType.Edit enabled=True",
        "PROTOCOL_EDIT=OK",
        "STEP2 NODE id=reference-input type=ControlType.Edit enabled=True",
        "REFERENCE_RETAINED=75",
        "STEP3 NODE id=name-input type=ControlType.Edit enabled=True",
        "STEP3 NODE id=form-enabled type=ControlType.CheckBox enabled=True",
        "NAME_ADOPTED=Probe",
        "NAME_EDIT=Probe UI",
        "TOGGLE_BEFORE=On",
        "TOGGLE_AFTER=Off",
        "STEP2_AGAIN NODE id=protocol-input type=ControlType.Edit enabled=True",
        "PROTOCOL_RETAINED={\"name\":\"Probe\"}",
    ] {
        assert!(wizard.contains(expected), "real wizard missed {expected}: {wizard}");
    }
    let final_step2 = wizard
        .split_once("STEP2_AGAIN COUNT=")
        .map(|(_, nodes)| nodes)
        .ok_or_else(missing)?;
    assert!(final_step2.contains("ControlType.Edit enabled=True"), "{wizard}");
    assert!(
        wizard.ends_with("PROTOCOL_RETAINED={\"name\":\"Probe\"}\r\n")
            || wizard.ends_with("PROTOCOL_RETAINED={\"name\":\"Probe\"}\n"),
        "{wizard}"
    );

    // A synthetic WM_DPICHANGED exercises the host's real message handler and
    // Direct2D/Accessibility scale transition without writing desktop settings.
    let (_scale_dir, scale) = probe("settings", "scale").ok_or_else(missing)?;
    assert!(scale.contains("WINDOW_FOUND"), "{scale}");
    assert!(scale.contains("DPI_CHANGED_VALUE=60"), "settings value changed across DPI transition: {scale}");
    assert!(scale.contains("DPI_RESTORED_VALUE=60"), "settings value changed after restoring scale: {scale}");
    assert!(scale.contains("DPI_RESTORED NODE id=input-220 type=ControlType.Edit enabled=True"), "{scale}");
    let start = field(&scale, "DPI_START ").ok_or_else(missing)?;
    let changed = field(&scale, "DPI_CHANGED_WINDOW ").ok_or_else(missing)?;
    let restored = field(&scale, "DPI_RESTORED_WINDOW ").ok_or_else(missing)?;
    let start_width = rect_coordinate(start, "width=").ok_or_else(missing)?;
    let changed_width = rect_coordinate(changed, "width=").ok_or_else(missing)?;
    let restored_width = rect_coordinate(restored, "width=").ok_or_else(missing)?;
    assert!(changed_width != start_width, "synthetic DPI change did not resize the window: {scale}");
    assert!(
        (restored_width - start_width).abs() <= 2,
        "DPI restore did not recover width: start={start_width} restored={restored_width}\n{scale}"
    );
    let original_field = rect_coordinate(field(&scale, "DPI_START_FIELD ").ok_or_else(missing)?, "width=").ok_or_else(missing)?;
    let changed_field =
        rect_coordinate(field(&scale, "DPI_CHANGED_FIELD ").ok_or_else(missing)?, "width=").ok_or_else(missing)?;
    let restored_field =
        rect_coordinate(field(&scale, "DPI_RESTORED_FIELD ").ok_or_else(missing)?, "width=").ok_or_else(missing)?;
    let original_dpi = rect_coordinate(start, "dpi=").ok_or_else(missing)?;
    let requested_dpi = rect_coordinate(field(&scale, "DPI_W_REQUEST ").ok_or_else(missing)?, "dpi=").ok_or_else(missing)?;
    assert!(
        (changed_field * original_dpi - original_field * requested_dpi).abs() <= 2 * original_dpi,
        "field geometry did not scale with DPI: original={original_field} changed={changed_field}\n{scale}"
    );
    assert!(
        (restored_field - original_field).abs() <= 2,
        "DPI restore did not recover field geometry: original={original_field} restored={restored_field}\n{scale}"
    );
    // The OS did not move the window to another monitor, so this intentionally
    // does not claim a hardware DPI switch; retained state and geometry are host evidence.

    let (_connect_dir, connect) = probe("connect", "connect").ok_or_else(missing)?;
    assert!(connect.contains("WINDOW_FOUND"), "{connect}");
    assert!(
        connect.contains("NODE id=new-device type=ControlType.Button enabled=True"),
        "Connect page has no enabled new-device choice: {connect}"
    );
    drop(devices_dir);
    Ok(())
}

fn field<'a>(output: &'a str, prefix: &str) -> Option<&'a str> {
    output.lines().find_map(|line| line.strip_prefix(prefix))
}

fn rect_coordinate(rect: &str, key: &str) -> Option<i32> {
    rect.split_whitespace().find_map(|part| part.strip_prefix(key)?.parse().ok())
}
