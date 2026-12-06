# Installs Bredvid's display driver package on this PC. Run it elevated; Bredvid Setup runs it
# (hidden, with -InstallerBestEffort) from the driver folder it installs.
# Bredvid's copy of Rubylight's install-local.ps1 by Ramazan Kara (MIT OR Apache-2.0); the
# logic is Rubylight's, the names and messages are Bredvid's.
#
# An unsigned package (build-package.ps1 without -TestSign, as GitHub Actions builds it) is
# signed here with a key that exists only for the length of this script.
# A UMDF driver needs no Microsoft signature: Plug and Play installs a package whose catalog
# chains to a root in LocalMachine\Root and whose signer is in TrustedPublisher, and WUDFHost
# loads the DLL (no embedded signature needed without /INTEGRITYCHECK). So this script
#   1. creates a self-signed code-signing certificate with a non-exportable key,
#   2. signs the package's catalog with it,
#   3. trusts the certificate (Root and TrustedPublisher) and deletes the private key,
#   4. installs the package and creates the Root\BredvidDisplay device if it is missing,
#   5. removes the certificate of the previous local install.
# Once the key is gone nobody, Bredvid included, can sign anything this PC trusts with it.
#
# On a PC whose policy refuses a driver signed here (Smart App Control, S mode, App Control),
# it installs nothing, removes an earlier install and says why. A failed fresh install is
# rolled back.
#
# -Uninstall removes the device, the packages and the certificate this script added.
# -InstallerBestEffort reports a refusal as one DRIVER_UNSUPPORTED line and a failure as one
# DRIVER_FAILED line instead of an error, as the Sunshine driver's install.ps1 does: Bredvid
# Setup quotes that line and finishes anyway.
param(
    # The folder with bredvid_display.inf/.dll/.cat: this script's own in the GitHub
    # Actions artifact, target\package in the source tree.
    [string] $Package = $(if (Test-Path -LiteralPath (Join-Path $PSScriptRoot 'bredvid_display.inf')) { $PSScriptRoot } else { Join-Path $PSScriptRoot 'target\package' }),
    # Creates the root device; the artifact carries it next to this script.
    [string] $NefConc = $(if (Test-Path -LiteralPath (Join-Path $PSScriptRoot 'nefconc.exe')) { Join-Path $PSScriptRoot 'nefconc.exe' }),
    [switch] $Uninstall,
    [switch] $InstallerBestEffort
)
$ErrorActionPreference = 'Stop'
$hardwareId = 'Root\BredvidDisplay'
$classGuid = '{4D36E968-E325-11CE-BFC1-08002BE10318}'
$state = 'HKLM:\SOFTWARE\Bredvid\Display'
$subject = 'CN=Bredvid Display (signed on this PC)'
# IddCx 1.10 (the driver's INF minimum) ships with Windows 11 23H2 (build 22631).
$minBuild = 22631
$script:restart = $false

function Get-WindowsBuild {
    $raw = (Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion' -ErrorAction SilentlyContinue).CurrentBuildNumber
    $parsed = 0
    if ($raw -and [int]::TryParse([string] $raw, [ref] $parsed)) { return $parsed }
    $null
}

function Remove-Trust([string] $thumbprint) {
    if (-not $thumbprint) { return }
    foreach ($store in 'Root', 'TrustedPublisher') {
        Get-Item "Cert:\LocalMachine\$store\$thumbprint" -ErrorAction SilentlyContinue | Remove-Item
    }
}
function Add-Trust([Security.Cryptography.X509Certificates.X509Certificate2] $certificate, [string[]] $stores) {
    # The public part only: no key ever reaches these stores.
    $public = [Security.Cryptography.X509Certificates.X509Certificate2]::new($certificate.RawData)
    foreach ($name in $stores) {
        $store = [Security.Cryptography.X509Certificates.X509Store]::new($name, 'LocalMachine')
        $store.Open('ReadWrite'); $store.Add($public); $store.Close()
    }
}
function Get-Packages {
    # pnputil's output is localized; the INF cache names the original file.
    Get-ChildItem "$env:SystemRoot\INF\oem*.inf" | Where-Object {
        Select-String -LiteralPath $_.FullName -Pattern '^\s*CatalogFile\s*=\s*bredvid_display\.cat' -Quiet
    } | ForEach-Object Name
}
function Get-Device {
    Get-PnpDevice -Class Display -ErrorAction SilentlyContinue | Where-Object { $_.HardwareID -contains $hardwareId }
}
function Invoke-Checked([string] $exe, [string[]] $arguments, [int[]] $ok = @(0)) {
    # Write-Host, not Out-Host: the information stream reaches a caller that redirects *>
    # (Bredvid Setup copies it into its log); Out-Host goes only to a console.
    & $exe @arguments | ForEach-Object { Write-Host $_ }
    if ($LASTEXITCODE -notin $ok) { throw "$(Split-Path -Leaf $exe) $($arguments -join ' ') failed with exit code $LASTEXITCODE" }
}
# pnputil, where 3010 means done once Windows restarts.
function Invoke-Restartable([string[]] $arguments, [int[]] $ok = @(0, 3010)) {
    Invoke-Checked pnputil $arguments $ok
    if ($LASTEXITCODE -eq 3010) { $script:restart = $true }
}
function Get-CurrentPackage {
    (Get-Device | Get-PnpDeviceProperty -KeyName DEVPKEY_Device_DriverInfPath).Data
}
function Add-Package([string] $inf) {
    Invoke-Restartable @('/add-driver', $inf, '/install') @(0, 259, 3010)
}
# Signs the catalog with a new key that is deleted before this returns; returns the certificate.
function Protect-Catalog([string] $catalog) {
    $signer = New-SelfSignedCertificate -Type CodeSigningCert -Subject $subject -CertStoreLocation Cert:\LocalMachine\My `
        -KeyExportPolicy NonExportable -KeyAlgorithm RSA -KeyLength 2048 -HashAlgorithm SHA256 -NotAfter (Get-Date).AddYears(50)
    try {
        $signature = Set-AuthenticodeSignature -LiteralPath $catalog -Certificate $signer -HashAlgorithm SHA256
        if ($signature.Status -notin 'Valid', 'UnknownError') { throw "signing the catalog failed: $($signature.StatusMessage)" }
        Add-Trust $signer 'Root', 'TrustedPublisher'
        if ((Get-AuthenticodeSignature -LiteralPath $catalog).Status -ne 'Valid') {
            throw 'the signed catalog does not verify'
        }
        $signer
    } catch {
        Remove-Trust $signer.Thumbprint
        throw
    } finally {
        # The key goes whatever happened above.
        Remove-Item "Cert:\LocalMachine\My\$($signer.Thumbprint)" -DeleteKey -ErrorAction SilentlyContinue
    }
}

# Why Windows will not load a driver signed on this PC, and what the user can do, or nothing:
# Smart App Control (on, not evaluating), S mode, or an App Control for Business (WDAC) policy
# enforcing user-mode code integrity. Each admits only publishers it already knows, never a
# certificate made here. The text is what this script reports.
#   SkuPolicyRequired (HKLM\SYSTEM\CurrentControlSet\Control\CI\Policy): 1 = S mode, 0 or
#     absent = not; Microsoft-Windows-CodeIntegrity-SkuPolicyRequired, learn.microsoft.com/
#     windows-hardware/customize/desktop/unattend/microsoft-windows-codeintegrity-skupolicyrequired
#   Win32_DeviceGuard.UsermodeCodeIntegrityPolicyEnforcementStatus: 0 off, 1 audit, 2 enforced,
#     as its CodeIntegrityPolicyEnforcementStatus sibling on learn.microsoft.com/windows/
#     security/hardware-security/enable-virtualization-based-protection-of-code-integrity
#     (the user-mode field itself is named in DISA's Windows STIG checks, not on that page).
#     Memory Integrity alone enforces only the kernel-mode one, which this does not read.
#   VerifiedAndReputablePolicyState (same key): 0 off, 1 on (enforce), 2 evaluation. Microsoft
#     does not document this value; the meaning is the one Windows Security's own toggle
#     writes and that published guides agree on. Evaluation never blocks, so only 1 counts.
function Get-Refusal {
    $policy = Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\CI\Policy' -ErrorAction SilentlyContinue
    if ($policy.VerifiedAndReputablePolicyState -eq 1) {
        return 'Smart App Control is on, and it refuses a display driver signed on this PC, so Bredvid cannot add displays here. Turning Smart App Control off (Windows Security, App and browser control) and running Bredvid Setup again installs it, but Windows cannot turn Smart App Control back on without a reset.'
    }
    if ($policy.SkuPolicyRequired -eq 1) {
        return 'Windows runs in S mode, which refuses a display driver signed on this PC, so Bredvid cannot add displays here. Switching out of S mode (free, in the Microsoft Store) and running Bredvid Setup again installs it.'
    }
    $guard = Get-CimInstance -Namespace root\Microsoft\Windows\DeviceGuard -ClassName Win32_DeviceGuard -ErrorAction SilentlyContinue
    if ($guard.UsermodeCodeIntegrityPolicyEnforcementStatus -eq 2) {
        return 'An App Control policy on this PC refuses a display driver signed on this PC, so Bredvid cannot add displays here. Ask whoever manages this PC to allow Bredvid''s display driver, then run Bredvid Setup again.'
    }
}
# Remove the device, every package and the certificate a recorded install added.
function Remove-Install($recorded) {
    # 3010: removed, but a device in use (a display the host still drives) goes at the
    # next restart.
    Get-Device | ForEach-Object { Invoke-Restartable @('/remove-device', $_.InstanceId) }
    foreach ($inf in Get-Packages) { Invoke-Restartable @('/delete-driver', $inf, '/uninstall', '/force') }
    Remove-Trust $recorded.LocalSigner
    Remove-Item $state -ErrorAction SilentlyContinue
}

function Install-Package {
    $recorded = Get-ItemProperty $state -ErrorAction SilentlyContinue
    $previous = $recorded.LocalSigner
    if ($Uninstall) {
        Remove-Install $recorded
        return
    }
    $build = Get-WindowsBuild
    if ($null -ne $build -and $build -lt $minBuild) {
        $script:refused = $true
        throw "Bredvid's display driver requires Windows 11 23H2 or later (IddCx 1.10, build $minBuild; this PC is on build $build)."
    }

    $catalog = Join-Path $Package 'bredvid_display.cat'
    $status = (Get-AuthenticodeSignature -LiteralPath $catalog).Status
    if ($status -ne 'NotSigned') { throw "$catalog is already signed ($status); this script signs an unsigned package" }
    $refusal = Get-Refusal
    if ($refusal) {
        # Before any certificate is made. An earlier install (Smart App Control can be on
        # since) leaves no device that cannot load behind.
        if ($recorded -or (Get-Device) -or (Get-Packages)) { Remove-Install $recorded }
        $script:refused = $true
        throw $refusal
    }
    $work = Join-Path ([IO.Path]::GetTempPath()) "bredvid-display-$([guid]::NewGuid())"
    New-Item -ItemType Directory $work | Out-Null
    foreach ($extension in 'inf', 'dll', 'cat') { Copy-Item -LiteralPath (Join-Path $Package "bredvid_display.$extension") $work }
    $signer = $null
    $backup = Join-Path $work 'backup'
    $exportedBackup = $false
    # What a failed install takes back: the packages and the device it added.
    $before = @(Get-Packages)
    $hadDevice = [bool](Get-Device)
    try {
        $signer = Protect-Catalog (Join-Path $work 'bredvid_display.cat')
        $inf = Join-Path $work 'bredvid_display.inf'
        # Track whether pnputil deferred installing `$ours` (3010) separately from deletions of
        # older packages so a 3010 on deleting an old package never skips verifying `$ours`.
        $addRestart = $false
        Add-Package $inf
        if ($LASTEXITCODE -eq 3010) { $addRestart = $true }
        if (-not (Get-Device)) {
            if (-not $NefConc) { throw "no $hardwareId device: pass -NefConc to create it" }
            Invoke-Checked $NefConc @('--create-device-node', '--class-name', 'Display', '--class-guid', $classGuid, '--hardware-id', $hardwareId)
            Add-Package $inf
            if ($LASTEXITCODE -eq 3010) { $addRestart = $true }
        }
        # The driver store keeps the INF as it is: this package is the one with its hash.
        $hash = (Get-FileHash -LiteralPath $inf).Hash
        $ours = Get-Packages | Where-Object { (Get-FileHash -LiteralPath "$env:SystemRoot\INF\$_").Hash -eq $hash } | Select-Object -First 1
        if (-not $ours) { throw 'the package is missing from the driver store after pnputil added it' }
        if ((Get-CurrentPackage) -ne $ours) {
            # A package that ranks higher keeps the device. Export prior packages before deleting them so rollback can restore them if proving `$ours` fails.
            $others = @(Get-Packages | Where-Object { $_ -ne $ours })
            if ($others.Count -gt 0) {
                New-Item -ItemType Directory $backup -Force | Out-Null
                foreach ($other in $others) {
                    & pnputil /export-driver $other $backup | Out-Null
                    if ($LASTEXITCODE -eq 0) { $exportedBackup = $true }
                }
                foreach ($other in $others) {
                    Invoke-Restartable @('/delete-driver', $other, '/uninstall', '/force')
                }
            }
            Add-Package $inf
            if ($LASTEXITCODE -eq 3010) { $addRestart = $true }
            if (-not $addRestart -and (Get-CurrentPackage) -ne $ours) { throw "the device uses $(Get-CurrentPackage), not $ours" }
        }
        # A device that cannot start (a policy this script did not recognise refused the
        # driver) counts as a failed install: nothing half-installed stays.
        $device = @(Get-Device)[0]
        $device | Format-List InstanceId, Status, Problem | Out-String | Write-Host
        if (-not $addRestart -and (-not $device -or $device.Status -ne 'OK')) {
            throw "Windows did not start the display driver ($($device.Status), problem $($device.Problem))"
        }
    } catch {
        $failure = $_
        try {
            if (-not $hadDevice) { Get-Device | ForEach-Object { pnputil /remove-device $_.InstanceId | Out-Null } }
            foreach ($added in @(Get-Packages | Where-Object { $_ -notin $before })) {
                pnputil /delete-driver $added /uninstall /force | Out-Null
            }
            if ($exportedBackup -and -not (Get-Packages)) {
                Get-ChildItem -LiteralPath $backup -Filter '*.inf' -Recurse | ForEach-Object {
                    pnputil /add-driver $_.FullName /install | Out-Null
                }
            }
        } catch { Write-Host "rolling back the display driver install: $_" }
        if ($signer) { Remove-Trust $signer.Thumbprint }
        throw $failure
    } finally {
        Remove-Item -Recurse -Force $work
    }
    # What -Uninstall and the next install clean up.
    if (-not (Test-Path $state)) { New-Item $state -Force | Out-Null }
    Set-ItemProperty $state LocalSigner $signer.Thumbprint
    # Older packages were signed by the previous local signer: delete them before its trust goes.
    foreach ($other in @(Get-Packages | Where-Object { $_ -ne $ours })) { pnputil /delete-driver $other | Out-Null }
    if ($previous -and $previous -ne $signer.Thumbprint) { Remove-Trust $previous }
}

try {
    Install-Package
} catch {
    if (-not $InstallerBestEffort) { throw }
    # One line Setup can quote. The innermost message names the failed step.
    $reason = $_.Exception
    while ($reason.InnerException) { $reason = $reason.InnerException }
    $kind = if ($script:refused) { 'DRIVER_UNSUPPORTED' } else { 'DRIVER_FAILED' }
    Write-Output "${kind}: $($reason.Message -replace '\s+', ' ')"
} finally {
    # Also after a failure: what pnputil did may still need the restart.
    if ($script:restart) { Write-Output 'RESTART_REQUIRED' }
}
