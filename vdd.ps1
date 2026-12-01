# Installs or removes the Virtual Display Driver (github.com/VirtualDrivers/Virtual-Display-Driver, signed build
# 24.12.24) for EdgeWarp. Must run as administrator:
#   powershell -ExecutionPolicy Bypass -File vdd.ps1 install
#   powershell -ExecutionPolicy Bypass -File vdd.ps1 uninstall
#   powershell -ExecutionPolicy Bypass -File vdd.ps1 restart    (if the virtual display stops working)
param([ValidateSet('install', 'uninstall', 'restart')][string]$Action = 'install')
$ErrorActionPreference = 'Stop'
$here = $PSScriptRoot
Start-Transcript -Path (Join-Path $here 'vdd.log') -Force | Out-Null
$hwid = 'Root\MttVDD'
$settingsDir = 'C:\VirtualDisplayDriver'

Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;

public static class VddDev {
    [StructLayout(LayoutKind.Sequential)]
    public struct SP_DEVINFO_DATA { public int cbSize; public Guid ClassGuid; public int DevInst; public IntPtr Reserved; }

    [DllImport("setupapi.dll", SetLastError = true)] static extern IntPtr SetupDiCreateDeviceInfoList(ref Guid g, IntPtr hwnd);
    [DllImport("setupapi.dll", SetLastError = true)] static extern IntPtr SetupDiGetClassDevs(ref Guid g, IntPtr enumerator, IntPtr hwnd, int flags);
    [DllImport("setupapi.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool SetupDiCreateDeviceInfo(IntPtr set, string name, ref Guid g, string desc, IntPtr hwnd, int flags, ref SP_DEVINFO_DATA d);
    [DllImport("setupapi.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool SetupDiSetDeviceRegistryProperty(IntPtr set, ref SP_DEVINFO_DATA d, int prop, byte[] buf, int size);
    [DllImport("setupapi.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool SetupDiGetDeviceRegistryProperty(IntPtr set, ref SP_DEVINFO_DATA d, int prop, out int type, byte[] buf, int size, out int req);
    [DllImport("setupapi.dll", SetLastError = true)] static extern bool SetupDiCallClassInstaller(int fn, IntPtr set, ref SP_DEVINFO_DATA d);
    [DllImport("setupapi.dll", SetLastError = true)] static extern bool SetupDiEnumDeviceInfo(IntPtr set, int i, ref SP_DEVINFO_DATA d);
    [DllImport("setupapi.dll")] static extern bool SetupDiDestroyDeviceInfoList(IntPtr set);
    [DllImport("newdev.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool UpdateDriverForPlugAndPlayDevices(IntPtr hwnd, string hwid, string inf, int flags, out bool reboot);

    const int SPDRP_HARDWAREID = 1, DICD_GENERATE_ID = 1, DIF_REGISTERDEVICE = 0x19, DIF_REMOVE = 5, INSTALLFLAG_FORCE = 1;
    static Guid Display = new Guid("4d36e968-e325-11ce-bfc1-08002be10318");

    static bool Matches(IntPtr set, ref SP_DEVINFO_DATA d, string hwid) {
        byte[] buf = new byte[2048]; int type, req;
        if (!SetupDiGetDeviceRegistryProperty(set, ref d, SPDRP_HARDWAREID, out type, buf, buf.Length, out req)) return false;
        foreach (string s in Encoding.Unicode.GetString(buf, 0, req).Split('\0'))
            if (string.Equals(s, hwid, StringComparison.OrdinalIgnoreCase)) return true;
        return false;
    }

    // Removes (remove=true) or counts devices with this hardware id.
    public static int Each(string hwid, bool remove) {
        Guid g = Display;
        IntPtr set = SetupDiGetClassDevs(ref g, IntPtr.Zero, IntPtr.Zero, 0);
        int n = 0;
        SP_DEVINFO_DATA d = new SP_DEVINFO_DATA(); d.cbSize = Marshal.SizeOf(d);
        for (int i = 0; SetupDiEnumDeviceInfo(set, i, ref d); i++) {
            if (!Matches(set, ref d, hwid)) continue;
            n++;
            if (remove && !SetupDiCallClassInstaller(DIF_REMOVE, set, ref d)) throw new Win32Exception();
        }
        SetupDiDestroyDeviceInfoList(set);
        return n;
    }

    public static void Create(string hwid) {
        Guid g = Display;
        IntPtr set = SetupDiCreateDeviceInfoList(ref g, IntPtr.Zero);
        SP_DEVINFO_DATA d = new SP_DEVINFO_DATA(); d.cbSize = Marshal.SizeOf(d);
        if (!SetupDiCreateDeviceInfo(set, "Display", ref g, null, IntPtr.Zero, DICD_GENERATE_ID, ref d)) throw new Win32Exception();
        byte[] ids = Encoding.Unicode.GetBytes(hwid + "\0\0");
        if (!SetupDiSetDeviceRegistryProperty(set, ref d, SPDRP_HARDWAREID, ids, ids.Length)) throw new Win32Exception();
        if (!SetupDiCallClassInstaller(DIF_REGISTERDEVICE, set, ref d)) throw new Win32Exception();
        SetupDiDestroyDeviceInfoList(set);
    }

    public static bool Update(string hwid, string inf) {
        bool reboot;
        if (!UpdateDriverForPlugAndPlayDevices(IntPtr.Zero, hwid, inf, INSTALLFLAG_FORCE, out reboot)) throw new Win32Exception();
        return reboot;
    }
}
'@

try {
    if ($Action -eq 'install') {
        # Fetch the official signed driver (v24.12.24, x64) if it isn't here yet, and verify it.
        $drvDir = Join-Path $here 'driver'
        if (-not (Test-Path (Join-Path $drvDir 'MttVDD.inf'))) {
            [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
            $url = 'https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/download/25.5.2/Signed-Driver-v24.12.24-x64.zip'
            $zip = Join-Path $env:TEMP 'edgewarp-vdd-driver.zip'
            Write-Output "Downloading $url"
            Invoke-WebRequest $url -OutFile $zip -UseBasicParsing
            $hash = (Get-FileHash $zip -Algorithm SHA256).Hash
            if ($hash -ne 'F93E7CE3D640C83C419B1B72D2C83B2D8E34D83E8B7BA11F3328A40D2DA82FA4') { throw "Driver download has an unexpected checksum ($hash)." }
            $tmp = Join-Path $env:TEMP 'edgewarp-vdd-driver'
            Expand-Archive $zip -DestinationPath $tmp -Force
            foreach ($f in 'MttVDD.inf', 'MttVDD.dll', 'mttvdd.cat') { Copy-Item (Join-Path $tmp $f) $drvDir -Force }
        }
        # Settings folder the driver reads; normal users may edit it so EdgeWarp can change the resolution.
        New-Item -ItemType Directory -Force $settingsDir | Out-Null
        Copy-Item (Join-Path $here 'driver\vdd_settings.xml') (Join-Path $settingsDir 'vdd_settings.xml') -Force
        & icacls $settingsDir /grant '*S-1-5-32-545:(OI)(CI)M' | Out-Null
        New-Item -Path 'HKLM:\SOFTWARE\MikeTheTech\VirtualDisplayDriver' -Force | Out-Null
        Set-ItemProperty -Path 'HKLM:\SOFTWARE\MikeTheTech\VirtualDisplayDriver' -Name VDDPATH -Value $settingsDir

        # Remove devices left behind by an earlier failed attempt (hardware id stored letter by letter).
        Get-PnpDevice -ErrorAction SilentlyContinue | Where-Object { $_.InstanceId -like 'ROOT\DISPLAY\*' -and $_.HardwareID -and $_.HardwareID[0].Length -eq 1 } |
            ForEach-Object { & pnputil /remove-device $_.InstanceId | Out-Null; Write-Output "Removed broken device $($_.InstanceId)" }
        if ([VddDev]::Each($hwid, $false) -eq 0) {
            [VddDev]::Create($hwid)
            Write-Output 'Created the virtual display device.'
        }
        $reboot = [VddDev]::Update($hwid, (Join-Path $here 'driver\MttVDD.inf'))
        Write-Output "Driver installed. Reboot needed: $reboot"
    }
    elseif ($Action -eq 'restart') {
        Get-PnpDevice -FriendlyName 'Virtual Display Driver' | ForEach-Object {
            & pnputil /restart-device $_.InstanceId | Out-Null
            Write-Output "Restarted $($_.InstanceId)"
        }
    }
    else {
        $n = [VddDev]::Each($hwid, $true)
        Write-Output "Removed $n virtual display device(s)."
        $oem = (& pnputil /enum-drivers) -join "`n" -split "`n`n" | Where-Object { $_ -match 'mttvdd\.inf' } |
            ForEach-Object { if ($_ -match '(oem\d+\.inf)') { $Matches[1] } }
        foreach ($o in $oem) { & pnputil /delete-driver $o /uninstall /force; Write-Output "Deleted driver package $o" }
        Remove-Item -Recurse -Force $settingsDir -ErrorAction SilentlyContinue
        Remove-Item -Recurse -Force 'HKLM:\SOFTWARE\MikeTheTech' -ErrorAction SilentlyContinue
        Write-Output 'Uninstalled.'
    }
}
catch {
    Write-Output "FAILED: $($_.Exception.Message)"
    exit 1
}
finally {
    Stop-Transcript | Out-Null
}
