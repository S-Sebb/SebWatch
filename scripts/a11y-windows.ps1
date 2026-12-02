# What a screen reader sees on Windows: launches SebWatch with isolated settings and inspects its
# live UI Automation (UIA) tree via AccessKit. Checks the own title bar caption buttons, tiles,
# column headers, bar segments (only clickable ones expose InvokePattern), row selection across a
# refresh without expanding, End/Kill button naming, Kill confirmation with Cancel focused,
# Pause/Resume, and the menu's Theme, Shortcut, and Version sections.
#
# Prints one PASS / FAIL line per check (matching scripts/a11y). Writes the UIA tree to
# target\logs\a11y-windows-tree.txt (or -TreePath) and app stdout/stderr logs beside it.
param(
    [string]$Exe = '',
    [string]$OutDir = '',
    [string]$TreePath = ''
)

$ErrorActionPreference = 'Stop'

$repoRoot = Split-Path -Parent $PSScriptRoot
if (-not $OutDir) {
    $OutDir = Join-Path $repoRoot 'target\logs'
}
New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
if (-not $TreePath) {
    $TreePath = Join-Path $OutDir 'a11y-windows-tree.txt'
}

if (-not $Exe) {
    $debugExe = Join-Path $repoRoot 'target\debug\sebwatch.exe'
    $releaseExe = Join-Path $repoRoot 'target\release\sebwatch.exe'
    if (Test-Path $debugExe) {
        $Exe = $debugExe
    } elseif (Test-Path $releaseExe) {
        $Exe = $releaseExe
    } else {
        Write-Output "FAIL binary: sebwatch.exe not found at $debugExe or $releaseExe (build it or pass -Exe)"
        exit 1
    }
} elseif (-not (Test-Path $Exe)) {
    Write-Output "FAIL binary: $Exe not found"
    exit 1
}
$Exe = (Resolve-Path $Exe).Path

Add-Type -Language CSharp @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

public static class SebWatchUia {
    // Win32 helpers for finding and focusing the SebWatch window.
    public delegate bool EnumProc(IntPtr hwnd, IntPtr lparam);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr lparam);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hwnd);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowText(IntPtr hwnd, StringBuilder sb, int max);

    public static IntPtr FindWindowForPid(uint pid) {
        IntPtr found = IntPtr.Zero;
        EnumWindows(delegate(IntPtr h, IntPtr l) {
            uint p = 0;
            GetWindowThreadProcessId(h, out p);
            if (p == pid && IsWindowVisible(h)) {
                StringBuilder sb = new StringBuilder(256);
                GetWindowText(h, sb, sb.Capacity);
                if (sb.ToString().StartsWith("SebWatch", StringComparison.OrdinalIgnoreCase)) {
                    found = h;
                    return false;
                }
            }
            return true;
        }, IntPtr.Zero);
        return found;
    }

    // Minimal UIA COM interfaces matching Windows SDK uiautomationclient.h vtable order.
    [ComImport, Guid("30cbe57d-d9d0-452a-ab13-7ac5ac4825ee"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    public interface IUIAutomation {
        void CompareElements_Unused();
        void CompareRuntimeIds_Unused();
        void GetRootElement_Unused();
        [PreserveSig] int ElementFromHandle(IntPtr hwnd, out IUIAutomationElement element);
        void ElementFromPoint_Unused();
        void GetFocusedElement_Unused();
        void GetRootElementBuildCache_Unused();
        void ElementFromHandleBuildCache_Unused();
        void ElementFromPointBuildCache_Unused();
        void GetFocusedElementBuildCache_Unused();
        void CreateTreeWalker_Unused();
        [PreserveSig] int get_ControlViewWalker(out IUIAutomationTreeWalker walker);
        void get_ContentViewWalker_Unused();
        [PreserveSig] int get_RawViewWalker(out IUIAutomationTreeWalker walker);
    }

    [ComImport, Guid("d22108aa-8ac5-49a5-837b-37bbb3d7591e"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    public interface IUIAutomationElement {
        [PreserveSig] int SetFocus();
        [PreserveSig] int GetRuntimeId([MarshalAs(UnmanagedType.SafeArray, SafeArraySubType = VarEnum.VT_I4)] out int[] runtimeId);
        void FindFirst_Unused();
        void FindAll_Unused();
        void FindFirstBuildCache_Unused();
        void FindAllBuildCache_Unused();
        void BuildUpdatedCache_Unused();
        [PreserveSig] int GetCurrentPropertyValue(int propertyId, [MarshalAs(UnmanagedType.Struct)] out object retVal);
        void GetCurrentPropertyValueEx_Unused();
        void GetCachedPropertyValue_Unused();
        void GetCachedPropertyValueEx_Unused();
        void GetCurrentPatternAs_Unused();
        void GetCachedPatternAs_Unused();
        [PreserveSig] int GetCurrentPattern(int patternId, [MarshalAs(UnmanagedType.IUnknown)] out object patternObject);
    }

    [ComImport, Guid("4042c624-389c-4afc-a630-9df854a541fc"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    public interface IUIAutomationTreeWalker {
        void GetParentElement_Unused();
        [PreserveSig] int GetFirstChildElement(IUIAutomationElement element, out IUIAutomationElement first);
        void GetLastChildElement_Unused();
        [PreserveSig] int GetNextSiblingElement(IUIAutomationElement element, out IUIAutomationElement next);
    }

    [ComImport, Guid("fb377fbe-8ea6-46d5-9c73-6499642d3059"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    public interface IUIAutomationInvokePattern {
        [PreserveSig] int Invoke();
    }

    [ComImport, Guid("a8efa66a-0fda-421a-9194-38021f3578ea"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    public interface IUIAutomationSelectionItemPattern {
        [PreserveSig] int Select();
    }

    [ComImport, Guid("94cf8058-9b8d-4ab9-8bfd-4cd0a33c8c70"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    public interface IUIAutomationTogglePattern {
        [PreserveSig] int Toggle();
    }

    public sealed class NodeInfo {
        public int Depth;
        public string ControlType;
        public string Name;
        public string Description;
        public string HelpText;
        public string ItemStatus;
        public string RuntimeId;
        public bool HasFocus;
        public bool IsEnabled;
        public bool IsOffscreen;
        public bool HasInvoke;
        public bool HasSelectionItem;
        public bool IsSelected;
        public bool HasToggle;
        public string ToggleState;
        public bool HasExpandCollapse;
        public string ExpandCollapseState;
        public IUIAutomationElement Element;
        public List<NodeInfo> Children = new List<NodeInfo>();
    }

    private const int UIA_InvokePatternId = 10000;
    private const int UIA_SelectionItemPatternId = 10010;
    private const int UIA_TogglePatternId = 10015;

    private const int UIA_ControlTypePropertyId = 30003;
    private const int UIA_NamePropertyId = 30005;
    private const int UIA_HasKeyboardFocusPropertyId = 30008;
    private const int UIA_IsEnabledPropertyId = 30010;
    private const int UIA_HelpTextPropertyId = 30013;
    private const int UIA_IsOffscreenPropertyId = 30022;
    private const int UIA_ItemStatusPropertyId = 30026;
    private const int UIA_IsExpandCollapsePatternAvailablePropertyId = 30028;
    private const int UIA_IsInvokePatternAvailablePropertyId = 30031;
    private const int UIA_IsSelectionItemPatternAvailablePropertyId = 30036;
    private const int UIA_IsTogglePatternAvailablePropertyId = 30041;
    private const int UIA_ExpandCollapseExpandCollapseStatePropertyId = 30070;
    private const int UIA_SelectionItemIsSelectedPropertyId = 30079;
    private const int UIA_ToggleToggleStatePropertyId = 30086;
    private const int UIA_FullDescriptionPropertyId = 30159;

    private static readonly IUIAutomation Uia = CreateAutomation();

    private static IUIAutomation CreateAutomation() {
        try {
            Type t8 = Type.GetTypeFromCLSID(new Guid("e22ad333-b25f-460c-83d0-0581107395c9"));
            return (IUIAutomation)Activator.CreateInstance(t8);
        } catch (COMException) {
            Type t = Type.GetTypeFromCLSID(new Guid("ff48dba4-60ef-4201-aa87-54103eef594e"));
            return (IUIAutomation)Activator.CreateInstance(t);
        }
    }

    private static string ControlTypeName(int id) {
        switch (id) {
            case 50000: return "Button";
            case 50001: return "Calendar";
            case 50002: return "CheckBox";
            case 50003: return "ComboBox";
            case 50004: return "Edit";
            case 50005: return "Hyperlink";
            case 50006: return "Image";
            case 50007: return "ListItem";
            case 50008: return "List";
            case 50009: return "Menu";
            case 50010: return "MenuBar";
            case 50011: return "MenuItem";
            case 50012: return "ProgressBar";
            case 50013: return "RadioButton";
            case 50014: return "ScrollBar";
            case 50015: return "Slider";
            case 50016: return "Spinner";
            case 50017: return "StatusBar";
            case 50018: return "Tab";
            case 50019: return "TabItem";
            case 50020: return "Text";
            case 50021: return "ToolBar";
            case 50022: return "ToolTip";
            case 50023: return "Tree";
            case 50024: return "TreeItem";
            case 50025: return "Custom";
            case 50026: return "Group";
            case 50027: return "Thumb";
            case 50028: return "DataGrid";
            case 50029: return "DataItem";
            case 50030: return "Document";
            case 50031: return "SplitButton";
            case 50032: return "Window";
            case 50033: return "Pane";
            case 50034: return "Header";
            case 50035: return "HeaderItem";
            case 50036: return "Table";
            case 50037: return "TitleBar";
            case 50038: return "Separator";
            case 50039: return "SemanticZoom";
            case 50040: return "AppBar";
            default: return "ControlType(" + id + ")";
        }
    }

    private static string GetString(IUIAutomationElement el, int propId) {
        object val;
        if (el.GetCurrentPropertyValue(propId, out val) != 0 || val == null) return "";
        string s = val as string;
        return s != null ? s : "";
    }

    private static bool GetBool(IUIAutomationElement el, int propId) {
        object val;
        if (el.GetCurrentPropertyValue(propId, out val) != 0 || val == null) return false;
        return (val is bool) && (bool)val;
    }

    private static int GetInt(IUIAutomationElement el, int propId, int fallback) {
        object val;
        if (el.GetCurrentPropertyValue(propId, out val) != 0 || val == null) return fallback;
        return (val is int) ? (int)val : fallback;
    }

    private static string GetRuntimeIdString(IUIAutomationElement el) {
        int[] ids;
        if (el.GetRuntimeId(out ids) != 0 || ids == null || ids.Length == 0) return "";
        return string.Join(".", ids);
    }

    public static List<NodeInfo> Walk(IntPtr hwnd) {
        List<NodeInfo> flat = new List<NodeInfo>();
        IUIAutomationElement root;
        if (Uia.ElementFromHandle(hwnd, out root) != 0 || root == null) {
            return flat;
        }
        IUIAutomationTreeWalker walker;
        if (Uia.get_ControlViewWalker(out walker) != 0 || walker == null) {
            return flat;
        }
        WalkNode(walker, root, 0, null, flat);
        return flat;
    }

    private static void WalkNode(IUIAutomationTreeWalker walker, IUIAutomationElement el, int depth, NodeInfo parent, List<NodeInfo> flat) {
        if (el == null || depth > 48) return;
        NodeInfo info;
        try {
            info = new NodeInfo();
            info.Depth = depth;
            info.ControlType = ControlTypeName(GetInt(el, UIA_ControlTypePropertyId, 0));
            info.Name = GetString(el, UIA_NamePropertyId);
            info.Description = GetString(el, UIA_FullDescriptionPropertyId);
            info.HelpText = GetString(el, UIA_HelpTextPropertyId);
            info.ItemStatus = GetString(el, UIA_ItemStatusPropertyId);
            info.RuntimeId = GetRuntimeIdString(el);
            info.HasFocus = GetBool(el, UIA_HasKeyboardFocusPropertyId);
            info.IsEnabled = GetBool(el, UIA_IsEnabledPropertyId);
            info.IsOffscreen = GetBool(el, UIA_IsOffscreenPropertyId);
            info.HasInvoke = GetBool(el, UIA_IsInvokePatternAvailablePropertyId);
            info.HasSelectionItem = GetBool(el, UIA_IsSelectionItemPatternAvailablePropertyId);
            info.IsSelected = info.HasSelectionItem && GetBool(el, UIA_SelectionItemIsSelectedPropertyId);
            info.HasToggle = GetBool(el, UIA_IsTogglePatternAvailablePropertyId);
            if (info.HasToggle) {
                int ts = GetInt(el, UIA_ToggleToggleStatePropertyId, -1);
                info.ToggleState = ts == 0 ? "Off" : ts == 1 ? "On" : ts == 2 ? "Indeterminate" : "";
            } else {
                info.ToggleState = "";
            }
            info.HasExpandCollapse = GetBool(el, UIA_IsExpandCollapsePatternAvailablePropertyId);
            if (info.HasExpandCollapse) {
                int ec = GetInt(el, UIA_ExpandCollapseExpandCollapseStatePropertyId, -1);
                info.ExpandCollapseState = ec == 0 ? "Collapsed" : ec == 1 ? "Expanded" : ec == 2 ? "PartiallyExpanded" : ec == 3 ? "LeafNode" : "";
            } else {
                info.ExpandCollapseState = "";
            }
            info.Element = el;
        } catch (COMException) {
            return;
        }
        flat.Add(info);
        if (parent != null) {
            parent.Children.Add(info);
        }

        IUIAutomationElement child = null;
        try {
            if (walker.GetFirstChildElement(el, out child) != 0) child = null;
        } catch (COMException) {
            child = null;
        }
        while (child != null) {
            WalkNode(walker, child, depth + 1, info, flat);
            IUIAutomationElement next = null;
            try {
                if (walker.GetNextSiblingElement(child, out next) != 0) next = null;
            } catch (COMException) {
                next = null;
            }
            child = next;
        }
    }

    public static bool Invoke(NodeInfo node) {
        if (node == null || node.Element == null) return false;
        object obj;
        if (node.Element.GetCurrentPattern(UIA_InvokePatternId, out obj) != 0 || obj == null) return false;
        IUIAutomationInvokePattern pat = obj as IUIAutomationInvokePattern;
        if (pat == null) return false;
        return pat.Invoke() == 0;
    }

    public static bool Select(NodeInfo node) {
        if (node == null || node.Element == null) return false;
        object obj;
        if (node.Element.GetCurrentPattern(UIA_SelectionItemPatternId, out obj) != 0 || obj == null) return false;
        IUIAutomationSelectionItemPattern pat = obj as IUIAutomationSelectionItemPattern;
        if (pat == null) return false;
        return pat.Select() == 0;
    }

    public static bool Toggle(NodeInfo node) {
        if (node == null || node.Element == null) return false;
        object obj;
        if (node.Element.GetCurrentPattern(UIA_TogglePatternId, out obj) != 0 || obj == null) return false;
        IUIAutomationTogglePattern pat = obj as IUIAutomationTogglePattern;
        if (pat == null) return false;
        return pat.Toggle() == 0;
    }

    public static string FormatTree(List<NodeInfo> nodes) {
        StringBuilder sb = new StringBuilder();
        foreach (NodeInfo n in nodes) {
            sb.Append(new string(' ', n.Depth * 2));
            sb.Append("[").Append(n.ControlType).Append("] '").Append(n.Name).Append("'");
            if (!string.IsNullOrEmpty(n.Description)) {
                sb.Append(" description='").Append(n.Description).Append("'");
            }
            if (!string.IsNullOrEmpty(n.HelpText)) {
                sb.Append(" help='").Append(n.HelpText).Append("'");
            }
            if (!string.IsNullOrEmpty(n.ItemStatus)) {
                sb.Append(" status='").Append(n.ItemStatus).Append("'");
            }
            List<string> states = new List<string>();
            if (n.HasFocus) states.Add("focused");
            if (n.IsSelected) states.Add("selected");
            if (!n.IsEnabled) states.Add("disabled");
            if (n.IsOffscreen) states.Add("offscreen");
            if (!string.IsNullOrEmpty(n.ToggleState)) states.Add("toggle=" + n.ToggleState);
            if (!string.IsNullOrEmpty(n.ExpandCollapseState)) states.Add("expand=" + n.ExpandCollapseState);
            if (states.Count > 0) {
                sb.Append(" [").Append(string.Join(", ", states)).Append("]");
            }
            List<string> patterns = new List<string>();
            if (n.HasInvoke) patterns.Add("Invoke");
            if (n.HasSelectionItem) patterns.Add("SelectionItem");
            if (n.HasToggle) patterns.Add("Toggle");
            if (n.HasExpandCollapse) patterns.Add("ExpandCollapse");
            if (patterns.Count > 0) {
                sb.Append(" {").Append(string.Join(", ", patterns)).Append("}");
            }
            sb.AppendLine();
        }
        return sb.ToString();
    }
}
'@

$ellipsis = [char]0x2026
$script:status = 0
$script:nodes = @()

function Check([string]$name, [bool]$ok, [string]$why) {
    if ($ok) {
        Write-Output "PASS $name"
    } else {
        Write-Output "FAIL ${name}: $why"
        $script:status = 1
    }
}

function Dump-Tree([IntPtr]$hwnd) {
    $list = [SebWatchUia]::Walk($hwnd)
    $script:nodes = @($list)
    $text = [SebWatchUia]::FormatTree($list)
    [IO.File]::WriteAllText($TreePath, $text, (New-Object Text.UTF8Encoding($false)))
}

function Get-AppRows {
    Get-ListItems 'Apps'
}

function Get-Buttons {
    $map = @{}
    foreach ($n in $script:nodes) {
        if ($n.ControlType -eq 'Button' -and $n.Name -and -not $map.ContainsKey($n.Name)) {
            $map[$n.Name] = $n
        }
    }
    $map
}

function Get-Descendants($node) {
    $out = New-Object System.Collections.Generic.List[object]
    $stack = New-Object System.Collections.Generic.Stack[object]
    for ($i = $node.Children.Count - 1; $i -ge 0; $i--) {
        $stack.Push($node.Children[$i])
    }
    while ($stack.Count -gt 0) {
        $cur = $stack.Pop()
        $out.Add($cur)
        for ($i = $cur.Children.Count - 1; $i -ge 0; $i--) {
            $stack.Push($cur.Children[$i])
        }
    }
    $out
}

function Get-ListItems([string]$listName) {
    $list = $script:nodes | Where-Object { $_.ControlType -eq 'List' -and $_.Name -eq $listName } | Select-Object -First 1
    if (-not $list) { return @() }
    @((Get-Descendants $list) | Where-Object { $_.ControlType -eq 'ListItem' })
}

function Get-GroupRadios([string]$groupName) {
    $group = $script:nodes | Where-Object { $_.ControlType -eq 'Group' -and $_.Name -eq $groupName } | Select-Object -First 1
    if (-not $group) { return @() }
    @((Get-Descendants $group) | Where-Object { $_.ControlType -eq 'RadioButton' })
}

function Get-BarSegments([string]$title) {
    $list = $script:nodes | Where-Object {
        $_.ControlType -eq 'List' -and ($_.Name -eq $title -or $_.Name -like "$title,*")
    } | Select-Object -First 1
    if (-not $list) { return @() }
    @((Get-Descendants $list) | Where-Object { $_.ControlType -eq 'ListItem' })
}

function Invoke-Button([IntPtr]$hwnd, [string]$name) {
    for ($attempt = 0; $attempt -lt 15; $attempt++) {
        $btns = Get-Buttons
        if ($btns.ContainsKey($name)) {
            try {
                if ([SebWatchUia]::Invoke($btns[$name])) { return $true }
            } catch { }
        }
        Start-Sleep -Milliseconds 400
        Dump-Tree $hwnd
    }
    $false
}

function Invoke-BarSegment([IntPtr]$hwnd, [string]$barTitle, [string]$segName) {
    for ($attempt = 0; $attempt -lt 8; $attempt++) {
        $seg = (Get-BarSegments $barTitle) | Where-Object {
            $_.HasInvoke -and $_.Name -eq $segName
        } | Select-Object -First 1
        if ($seg) {
            try {
                if ([SebWatchUia]::Invoke($seg)) { return $true }
            } catch { }
        }
        Start-Sleep -Milliseconds 300
        Dump-Tree $hwnd
    }
    $false
}

function Select-AppRow([IntPtr]$hwnd, [int]$index) {
    for ($attempt = 0; $attempt -lt 6; $attempt++) {
        $rows = Get-AppRows
        if ($index -lt $rows.Count) {
            try {
                if ([SebWatchUia]::Select($rows[$index])) { return $true }
                if ([SebWatchUia]::Invoke($rows[$index])) { return $true }
            } catch { }
        }
        Start-Sleep -Milliseconds 300
        Dump-Tree $hwnd
    }
    $false
}

# Fail clearly if another SebWatch instance is already running in this session (single-instance mutex).
$existing = @(Get-Process -Name 'sebwatch' -ErrorAction SilentlyContinue)
if ($existing.Count -gt 0) {
    $pids = ($existing | ForEach-Object { $_.Id }) -join ', '
    Write-Output "FAIL already running: close existing sebwatch.exe before running this check (PIDs: $pids)"
    exit 1
}

# Isolate APPDATA and LOCALAPPDATA so this run never touches a user's settings or caches.
$tempHome = Join-Path ([IO.Path]::GetTempPath()) ("sebwatch-a11y-" + [guid]::NewGuid().ToString('N'))
$tempRoaming = Join-Path $tempHome 'roaming'
$tempLocal = Join-Path $tempHome 'local'
New-Item -ItemType Directory -Path $tempRoaming, $tempLocal -Force | Out-Null

$origAppData = $env:APPDATA
$origLocalAppData = $env:LOCALAPPDATA
$proc = $null

try {
    $env:APPDATA = $tempRoaming
    $env:LOCALAPPDATA = $tempLocal
    $appOut = Join-Path $OutDir 'a11y-windows-app.out.log'
    $appErr = Join-Path $OutDir 'a11y-windows-app.err.log'
    $proc = Start-Process -FilePath $Exe -PassThru -RedirectStandardOutput $appOut -RedirectStandardError $appErr
    $env:APPDATA = $origAppData
    $env:LOCALAPPDATA = $origLocalAppData

    $hwnd = [IntPtr]::Zero
    $clock = [Diagnostics.Stopwatch]::StartNew()
    while ($hwnd -eq [IntPtr]::Zero -and $clock.ElapsedMilliseconds -lt 30000 -and -not $proc.HasExited) {
        Start-Sleep -Milliseconds 200
        $hwnd = [SebWatchUia]::FindWindowForPid([uint32]$proc.Id)
    }
    if ($proc.HasExited) {
        Write-Output "FAIL app exited early (code $($proc.ExitCode); see $appErr)"
        exit 1
    }
    if ($hwnd -eq [IntPtr]::Zero) {
        Write-Output "FAIL window did not appear within 30 s (see $appErr)"
        exit 1
    }

    [void][SebWatchUia]::SetForegroundWindow($hwnd)

    # Wait for AccessKit to publish the first reading's rows (up to 30 s).
    $rows = @()
    $clock.Restart()
    while ($clock.ElapsedMilliseconds -lt 30000 -and -not $proc.HasExited) {
        Dump-Tree $hwnd
        $rows = Get-AppRows
        if ($rows.Count -gt 3) { break }
        Start-Sleep -Milliseconds 500
    }
    if ($rows.Count -le 3) {
        Write-Output "FAIL app rows did not appear in UIA within 30 s (found $($rows.Count); see $TreePath)"
        exit 1
    }

    # 1. Own title bar controls: Menu, Minimise, Maximise/Restore, Close.
    $btns = Get-Buttons
    $maxName = if ($btns.ContainsKey('Maximise')) { 'Maximise' } elseif ($btns.ContainsKey('Restore')) { 'Restore' } else { '' }
    $captionNames = @('Menu', 'Minimise', $maxName, 'Close')
    $badCaptions = @($captionNames | Where-Object {
        -not $_ -or -not ($btns.ContainsKey($_) -and $btns[$_].IsEnabled -and $btns[$_].HasInvoke)
    })
    $captionOk = ($maxName -ne '') -and ($badCaptions.Count -eq 0)
    $captionDesc = ($captionNames | Where-Object { $_ } | ForEach-Object {
        if ($btns.ContainsKey($_)) { "$_(enabled=$($btns[$_].IsEnabled),invoke=$($btns[$_].HasInvoke))" } else { "$_(missing)" }
    }) -join ', '
    Check 'own title bar controls in UIA' $captionOk $captionDesc

    $menuBtn = $btns['Menu']
    $menuDescOk = $menuBtn -and ($menuBtn.Description -like '*Theme*') -and ($menuBtn.Description -like '*shortcut*') -and ($menuBtn.Description -like '*version*')
    Check 'menu button describes Theme, shortcut and version' ([bool]$menuDescOk) "description='$($menuBtn.Description)'"

    # 2. Tiles (Totals list): CPU first, Disk present, Network last, with values in descriptions.
    $tiles = Get-ListItems 'Totals'
    $tileNames = @($tiles | ForEach-Object { $_.Name })
    $diskTile = $tiles | Where-Object { $_.Name -eq 'Disk' } | Select-Object -First 1
    $tilesOk = $tiles.Count -ge 3 -and $tileNames[0] -eq 'CPU' -and ($null -ne $diskTile) -and $tileNames[-1] -eq 'Network' `
        -and ($tiles[0].Description -match 'cores|unavailable') `
        -and ($diskTile.Description -match 'MB/s|KB/s|GB/s|B/s|unavailable') `
        -and ($tiles[-1].Description -match 'Down|unavailable')
    $tileSummary = ($tiles | ForEach-Object { "$($_.Name)='$($_.Description)'" }) -join '; '
    Check 'tiles have CPU, Disk, Network and readable descriptions' $tilesOk $tileSummary

    # 2b. Page tabs: RAM, VRAM, Disk; selecting VRAM exposes the VRAM tab panel.
    $tabList = $script:nodes | Where-Object { $_.ControlType -eq 'Tab' } | Select-Object -First 1
    $tabs = if ($tabList) { @((Get-Descendants $tabList) | Where-Object { $_.ControlType -eq 'TabItem' }) } else { @() }
    $tabNames = @($tabs | ForEach-Object { $_.Name })
    Check 'page tabs are RAM, VRAM and Disk' (($tabNames -join '|') -eq 'RAM|VRAM|Disk') "tabs=$($tabNames -join ', ')"
    $vramTab = $tabs | Where-Object { $_.Name -eq 'VRAM' } | Select-Object -First 1
    if ($vramTab) {
        $selectedVram = [SebWatchUia]::Select($vramTab) -or [SebWatchUia]::Invoke($vramTab)
        Start-Sleep -Milliseconds 500
        Dump-Tree $hwnd
        $vramPanel = $script:nodes | Where-Object { $_.ControlType -eq 'Pane' -and $_.Name -eq 'VRAM' } | Select-Object -First 1
        Check 'VRAM tab exposes VRAM tab panel' ($selectedVram -and ($null -ne $vramPanel)) "selected=$selectedVram, panel=$($null -ne $vramPanel)"
        $ramTab = $script:nodes | Where-Object { $_.ControlType -eq 'TabItem' -and $_.Name -eq 'RAM' } | Select-Object -First 1
        if ($ramTab) {
            [void]([SebWatchUia]::Select($ramTab) -or [SebWatchUia]::Invoke($ramTab))
            Start-Sleep -Milliseconds 500
            Dump-Tree $hwnd
            $rows = Get-AppRows
        }
    } else {
        Check 'VRAM tab exposes VRAM tab panel' $false 'VRAM tab missing'
    }

    # 3. Column headers: Name first, RAM in use, CPU (cores); Windows-hidden columns absent.
    $headers = Get-ListItems 'Columns'
    $headerNames = @($headers | ForEach-Object { $_.Name })
    $headerAbout = @{}
    foreach ($h in $headers) { $headerAbout[$h.Name] = $h.Description }
    $hiddenOnWindows = @('Swapped out', 'File cache', 'Disk', 'Download', 'Upload')
    $unexpected = @($headerNames | Where-Object { $hiddenOnWindows -contains $_ })
    $headersOk = $headerNames.Count -ge 3 -and $headerNames[0] -eq 'Name' `
        -and ($headerNames -contains 'RAM in use') -and ($headerNames -contains 'CPU (cores)') `
        -and ($headerAbout['CPU (cores)'] -eq '1.00 = one core') `
        -and $unexpected.Count -eq 0
    Check 'column headers match Windows capabilities, Name first' $headersOk "headers=$($headerNames -join ', '); CPU about='$($headerAbout['CPU (cores)'])'"

    # 4. Bar sections: Memory bar segments exist; only clickable segments expose InvokePattern.
    $memSegments = Get-BarSegments 'Memory'
    $pageSegments = Get-BarSegments 'Page file'
    $barSegments = @($memSegments) + @($pageSegments)
    $segOk = $memSegments.Count -ge 3 -and (@($memSegments | Where-Object { -not $_.Name -or -not $_.Description }).Count -eq 0)
    Check 'memory bar segments have names and descriptions' $segOk "count=$($memSegments.Count)"

    $inert = @(
        'Free', 'Free swap', 'File cache/available', 'Zswap pool', 'Compressed memory',
        'Closed apps (cache)', 'Kernel, drivers and unattributed',
        'Used, not split by app', 'Driver and other', 'Used swap', 'In use'
    )
    $acting = @($barSegments | Where-Object { $_.HasInvoke } | ForEach-Object { $_.Name } | Select-Object -Unique)
    $inertActing = @($acting | Where-Object { $inert -contains $_ })
    $rowNames = @($rows | ForEach-Object { $_.Name })
    $unknownActing = @($acting | Where-Object {
        if ($_ -eq 'Other apps') { return $false }
        $segPrefix = $_.TrimEnd($ellipsis)
        (@($rowNames | Where-Object { $_.StartsWith($segPrefix) }).Count -eq 0)
    })
    Check 'only clickable bar sections expose InvokePattern' ($acting.Count -gt 0 -and $inertActing.Count -eq 0 -and $unknownActing.Count -eq 0) "invokable=$($acting -join ', '); inert=$($inertActing -join ', '); unmatched=$($unknownActing -join ', ')"

    # 5. App rows have names, values, collapsed state, and survive a refresh.
    $rowsOk = $rows.Count -gt 3 -and (@($rows | Where-Object { -not $_.Name -or $_.Description -notlike '*RAM in use*' }).Count -eq 0)
    Check 'rows have names and values' $rowsOk "count=$($rows.Count)"

    $collapsedOk = (@($rows | Where-Object {
        -not ($_.Description.StartsWith('collapsed, ') -and $_.HasExpandCollapse -and $_.ExpandCollapseState -eq 'Collapsed' -and $_.HasSelectionItem)
    }).Count -eq 0)
    $firstRowInfo = if ($rows.Count -gt 0) { "name='$($rows[0].Name)' desc='$($rows[0].Description)' expand=$($rows[0].ExpandCollapseState) sel=$($rows[0].HasSelectionItem)" } else { 'none' }
    Check 'app rows expose collapsed state and selection pattern' $collapsedOk $firstRowInfo

    $beforeIds = @($rows | Where-Object { $_.RuntimeId } | ForEach-Object { $_.RuntimeId })
    $beforeAllHaveIds = ($beforeIds.Count -eq $rows.Count)
    Start-Sleep -Milliseconds 2500
    Dump-Tree $hwnd
    $rows = Get-AppRows
    $afterIds = @($rows | Where-Object { $_.RuntimeId } | ForEach-Object { $_.RuntimeId })
    $afterAllHaveIds = ($afterIds.Count -eq $rows.Count)
    $kept = @($beforeIds | Where-Object { $afterIds -contains $_ }).Count
    $expectedKept = [Math]::Min($beforeIds.Count, $afterIds.Count)
    $beforeSample = ($beforeIds | Select-Object -First 3) -join '; '
    $afterSample = ($afterIds | Select-Object -First 3) -join '; '
    $idsOk = $beforeAllHaveIds -and $afterAllHaveIds -and ($expectedKept -gt 0) -and ($kept -eq $expectedKept)
    Check 'rows keep their UIA identities across a refresh' $idsOk "$kept of $expectedKept kept (before=[$beforeSample], after=[$afterSample])"

    # 6. Row selection via UIA: selects without expanding, End/Kill name it, kept across refresh.
    $pickedName = $null
    $maxTry = [Math]::Min(15, $rows.Count)
    for ($i = 0; $i -lt $maxTry; $i++) {
        $candidate = $rows[$i].Name
        if ($candidate -like 'SebWatch*') { continue }
        if (-not (Select-AppRow $hwnd $i)) { continue }
        Start-Sleep -Milliseconds 800
        Dump-Tree $hwnd
        $btns = Get-Buttons
        $endBtn = @($btns.Keys | Where-Object { $_ -like 'End *' })
        $killBtn = @($btns.Keys | Where-Object { $_ -like 'Kill *' })
        if ($endBtn.Count -eq 1 -and $killBtn.Count -eq 1) {
            $selectedRows = @(Get-AppRows | Where-Object { $_.IsSelected })
            if ($selectedRows.Count -eq 1) {
                $pickedName = $selectedRows[0].Name
                break
            }
        }
    }

    $selectedRows = @(Get-AppRows | Where-Object { $_.IsSelected })
    $selectOk = ($null -ne $pickedName) -and ($selectedRows.Count -eq 1) `
        -and ($selectedRows[0].ExpandCollapseState -eq 'Collapsed') `
        -and $selectedRows[0].Description.StartsWith('collapsed, ')
    Check 'selecting a row via UIA selects without expanding' $selectOk "picked='$pickedName', selected=$($selectedRows.Count), expand=$($selectedRows[0].ExpandCollapseState)"

    if ($null -eq $pickedName) {
        Write-Output "FAIL cannot continue End/Kill checks: no endable app row found (see $TreePath)"
        exit 1
    }

    $btns = Get-Buttons
    $endKey = @($btns.Keys | Where-Object { $_ -like 'End *' }) | Select-Object -First 1
    $killKey = @($btns.Keys | Where-Object { $_ -like 'Kill *' }) | Select-Object -First 1
    $endSuffix = if ($endKey) { $endKey.Substring(4).TrimEnd($ellipsis) } else { '' }
    $killSuffix = if ($killKey) { $killKey.Substring(5).TrimEnd($ellipsis) } else { '' }
    $namesMatch = ($endKey -and $killKey -and $pickedName.StartsWith($endSuffix) -and $pickedName.StartsWith($killSuffix))
    Check 'End and Kill buttons name the selected app' $namesMatch "end='$endKey', kill='$killKey', row='$pickedName'"

    Start-Sleep -Milliseconds 3500
    Dump-Tree $hwnd
    $selectedAfter = @(Get-AppRows | Where-Object { $_.IsSelected })
    $selectedAfterNames = @($selectedAfter | ForEach-Object { $_.Name })
    $keptSelection = ($selectedAfter.Count -eq 1) -and ($selectedAfter[0].Name -eq $pickedName)
    Check 'selection stays on the row across a refresh' $keptSelection "selected=$($selectedAfterNames -join ', '), expected='$pickedName'"

    # 7. Kill confirmation: opens with Cancel focused, bar section ignored under dialog, Cancel dismisses.
    $fgOk = [SebWatchUia]::SetForegroundWindow($hwnd)
    $invokedKill = Invoke-Button $hwnd $killKey
    Start-Sleep -Milliseconds 800
    Dump-Tree $hwnd
    $btns = Get-Buttons
    $dialogOk = $invokedKill -and $btns.ContainsKey('Kill') -and $btns.ContainsKey('Cancel') -and $btns['Cancel'].HasFocus
    Check 'Kill asks first with Cancel focused' $dialogOk "fg=$fgOk, invoked=$invokedKill, hasKill=$($btns.ContainsKey('Kill')), hasCancel=$($btns.ContainsKey('Cancel')), cancelFocused=$($btns['Cancel'].HasFocus)"

    # Invoking another bar section while the Kill dialog is open must not change the target app.
    $otherSeg = (Get-BarSegments 'Memory') | Where-Object {
        $_.HasInvoke -and ($inert -notcontains $_.Name) -and $_.Name -ne 'Other apps' `
            -and -not $pickedName.StartsWith($_.Name.TrimEnd($ellipsis))
    } | Select-Object -First 1
    $otherSegName = if ($otherSeg) { $otherSeg.Name } else { $null }
    if ($otherSegName) {
        $invokedSeg = Invoke-BarSegment $hwnd 'Memory' $otherSegName
        Start-Sleep -Milliseconds 600
        Dump-Tree $hwnd
        $btnsNow = Get-Buttons
        $endNow = $btnsNow.Keys | Where-Object { $_ -like 'End *' } | Select-Object -First 1
        $endNowSuffix = if ($endNow) { $endNow.Substring(4).TrimEnd($ellipsis) } else { '' }
        Check 'a bar section does nothing under the Kill dialog' ($invokedSeg -and $btnsNow.ContainsKey('Cancel') -and $null -ne $endNow -and $pickedName.StartsWith($endNowSuffix)) "invoked=$invokedSeg, dialogOpen=$($btnsNow.ContainsKey('Cancel')), seg='$otherSegName', endNow='$endNow'"
    } else {
        Check 'a bar section does nothing under the Kill dialog' $false "no clickable Memory bar segment other than '$pickedName'"
    }

    $invokedCancel = Invoke-Button $hwnd 'Cancel'
    Start-Sleep -Milliseconds 800
    Dump-Tree $hwnd
    $btns = Get-Buttons
    $stillListed = @(Get-AppRows | Where-Object { $_.Name -eq $pickedName }).Count -gt 0
    Check 'Cancel dismisses Kill dialog without killing the app' ($invokedCancel -and -not $btns.ContainsKey('Cancel') -and $stillListed) "invoked=$invokedCancel, cancelGone=$(-not $btns.ContainsKey('Cancel')), stillListed=$stillListed"

    # Invoking an app bar section outside the dialog selects that app's row.
    if ($otherSegName) {
        $invokedSeg = Invoke-BarSegment $hwnd 'Memory' $otherSegName
        Start-Sleep -Milliseconds 800
        Dump-Tree $hwnd
        $selectedSeg = @(Get-AppRows | Where-Object { $_.IsSelected } | ForEach-Object { $_.Name })
        $prefix = $otherSegName.TrimEnd($ellipsis)
        Check 'invoking a bar section selects its app row' ($invokedSeg -and $selectedSeg.Count -eq 1 -and $selectedSeg[0].StartsWith($prefix)) "invoked=$invokedSeg, seg='$otherSegName', selected=$($selectedSeg -join ', ')"
    } else {
        Check 'invoking a bar section selects its app row' $false "no clickable Memory bar segment other than '$pickedName'"
    }

    # 8. Pause / Resume: Pause turns into Resume with Paused banner; Resume returns to Pause.
    $invokedPause = Invoke-Button $hwnd 'Pause'
    Start-Sleep -Milliseconds 800
    Dump-Tree $hwnd
    $btns = Get-Buttons
    $pausedStrip = @($script:nodes | Where-Object { $_.Name -like 'Paused at *' } | ForEach-Object { $_.Name } | Select-Object -Unique)
    Check 'Pause turns into Resume with paused banner' ($invokedPause -and $btns.ContainsKey('Resume') -and $pausedStrip.Count -eq 1) "invoked=$invokedPause, hasResume=$($btns.ContainsKey('Resume')), strip=$($pausedStrip -join ', ')"

    $invokedResume = Invoke-Button $hwnd 'Resume'
    Start-Sleep -Milliseconds 800
    Dump-Tree $hwnd
    $btns = Get-Buttons
    $pausedAfter = @($script:nodes | Where-Object { $_.Name -like 'Paused at *' })
    Check 'Resume returns to Pause and clears paused banner' ($invokedResume -and $btns.ContainsKey('Pause') -and $pausedAfter.Count -eq 0) "invoked=$invokedResume, hasPause=$($btns.ContainsKey('Pause')), stripCount=$($pausedAfter.Count)"

    # 9. Menu: Theme and Language radio groups, Windows Shortcut section, Version section.
    $invokedMenu = Invoke-Button $hwnd 'Menu'
    Start-Sleep -Milliseconds 800
    Dump-Tree $hwnd

    $themeRadios = Get-GroupRadios 'Theme'
    $themeNames = @($themeRadios | ForEach-Object { $_.Name })
    $themeSelected = @($themeRadios | Where-Object { $_.IsSelected } | ForEach-Object { $_.Name })
    $wantThemes = @('System', 'Windows Light', 'Windows Dark', 'SebChat')
    $themesOk = $invokedMenu -and (($themeNames -join '|') -eq ($wantThemes -join '|')) -and ($themeSelected.Count -eq 1)
    Check 'menu Theme items are Windows radio buttons with one selected' $themesOk "items=$($themeNames -join ', '); selected=$($themeSelected -join ', ')"

    $langRadios = Get-GroupRadios 'Language'
    $langNames = @($langRadios | ForEach-Object { $_.Name })
    $langSelected = @($langRadios | Where-Object { $_.IsSelected } | ForEach-Object { $_.Name })
    $zhCn = "$([char]0x7B80)$([char]0x4F53)$([char]0x4E2D)$([char]0x6587)"
    $wantLanguages = @('System', 'English', $zhCn)
    $languagesOk = $invokedMenu -and (($langNames -join '|') -eq ($wantLanguages -join '|')) -and ($langSelected.Count -eq 1)
    Check 'menu Language items are radio buttons with one selected' $languagesOk "items=$($langNames -join ', '); selected=$($langSelected -join ', ')"

    $btns = Get-Buttons
    $changeShortcutName = "Change shortcut$ellipsis"
    $changeBtn = $btns[$changeShortcutName]
    $useShortcut = $btns['Use the shortcut']
    $shortcutOk = ($null -ne $changeBtn -and $changeBtn.HasInvoke) `
        -and ($null -ne $useShortcut -and $useShortcut.HasToggle)
    Check 'menu Shortcut section has Change shortcut and Use the shortcut' $shortcutOk "change=$(if ($changeBtn) { "invoke=$($changeBtn.HasInvoke)" } else { 'missing' }), switch=$(if ($useShortcut) { "toggle=$($useShortcut.HasToggle)" } else { 'missing' })"

    $patchNotes = $btns['Patch notes']
    $checkUpdates = $btns['Check for updates']
    $autoCheck = $btns['Check automatically']
    $versionOk = ($null -ne $patchNotes -and $patchNotes.HasInvoke) `
        -and ($null -ne $checkUpdates -and $checkUpdates.HasInvoke) `
        -and ($null -ne $autoCheck -and $autoCheck.HasToggle)
    Check 'menu Version section has Patch notes, Check for updates and Check automatically' $versionOk "patch=$($null -ne $patchNotes), check=$($null -ne $checkUpdates), auto=$(if ($autoCheck) { "toggle=$($autoCheck.HasToggle)" } else { 'missing' })"

    # 10. Page file and commit charge info popup (parity with Linux swap popup check).
    $infoBtn = $btns['Page file and commit charge']
    Check 'page file info popup button' ($null -ne $infoBtn -and $infoBtn.HasInvoke) "present=$($null -ne $infoBtn)"
    $invokedInfo = Invoke-Button $hwnd 'Page file and commit charge'
    Start-Sleep -Milliseconds 800
    Dump-Tree $hwnd
    $infoLines = @{}
    foreach ($n in $script:nodes) {
        if (($n.Name -eq 'Page file' -or $n.Name -eq 'Commit charge') -and $n.Description) {
            $infoLines[$n.Name] = $n.Description
        }
    }
    $infoOk = $invokedInfo -and ($infoLines['Page file'] -like '* of *') -and ($infoLines['Commit charge'] -like '* of *')
    Check 'page file info popup lines' $infoOk "invoked=$invokedInfo, Page file='$($infoLines['Page file'])', Commit charge='$($infoLines['Commit charge'])'"
} finally {
    $env:APPDATA = $origAppData
    $env:LOCALAPPDATA = $origLocalAppData
    if ($proc -and -not $proc.HasExited) {
        try { $proc.Kill() } catch { }
        try { [void]$proc.WaitForExit(5000) } catch { }
    }
    if (Test-Path $tempHome) {
        Remove-Item -Path $tempHome -Recurse -Force -ErrorAction SilentlyContinue
    }
}

exit $script:status
