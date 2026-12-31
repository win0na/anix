param(
  [string]$BundleRoot = 'C:\ProgramData\awin\bundle',
  [string]$WorkRoot = 'C:\ProgramData\awin',
  [int]$EspSizeGB = 1,
  [int]$StagingSizeGB = 4,
  [int]$RootSizeGB = 300,
  [switch]$DryRun,
  [switch]$Reset,
  [switch]$ForceRollback
)

$ErrorActionPreference = 'Stop'
if ($Reset -and $DryRun) {
  Write-Output '-Reset cannot be combined with -DryRun'
  exit 2
}
$LogPath = Join-Path $WorkRoot 'stage.log'
$JournalPath = Join-Path $WorkRoot 'state.json'
$BackupDir = Join-Path $WorkRoot 'backup'
$EfiGlobalGuid = '{8be4df61-93ca-11d2-aa0d-00e098032b8c}'
$BasicDataGuid = '{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}'
$EspTypeGuid = '{c12a7328-f81f-11d2-ba4b-00a0c93ec93b}'
$LinuxFsTypeGuid = '{0fc63daf-8483-4772-8e79-3d69d8477de4}'

function Write-Log {
  param([string]$Message)
  $line = '{0:o} {1}' -f (Get-Date), $Message
  Add-Content -Path $LogPath -Value $line -Encoding UTF8
  Write-Host $line
}

function Save-Journal {
  param([hashtable]$State)
  if ($DryRun) { return }
  $tempPath = "$JournalPath.tmp"
  $State | ConvertTo-Json -Depth 8 | Set-Content -Path $tempPath -Encoding UTF8
  Move-Item -Path $tempPath -Destination $JournalPath -Force
}

Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class EfiNative {
  [StructLayout(LayoutKind.Sequential)] public struct LUID { public uint LowPart; public int HighPart; }
  [StructLayout(LayoutKind.Sequential)] public struct TOKEN_PRIVILEGES { public uint PrivilegeCount; public LUID Luid; public uint Attributes; }
  [DllImport("kernel32.dll", SetLastError=true, CharSet=CharSet.Unicode)]
  public static extern bool GetFirmwareEnvironmentVariableEx(string name, string guid, byte[] buffer, uint size, out uint attributes);
  [DllImport("kernel32.dll", SetLastError=true, CharSet=CharSet.Unicode)]
  public static extern bool SetFirmwareEnvironmentVariableEx(string name, string guid, byte[] buffer, uint size, uint attributes);
  [DllImport("advapi32.dll", SetLastError=true)]
  static extern bool OpenProcessToken(IntPtr process, uint access, out IntPtr token);
  [DllImport("advapi32.dll", SetLastError=true, CharSet=CharSet.Unicode)]
  static extern bool LookupPrivilegeValue(string system, string name, out LUID luid);
  [DllImport("advapi32.dll", SetLastError=true)]
  static extern bool AdjustTokenPrivileges(IntPtr token, bool disableAll, ref TOKEN_PRIVILEGES state, uint length, IntPtr previous, IntPtr returnLength);
  [DllImport("kernel32.dll")] static extern IntPtr GetCurrentProcess();
  public static void EnablePrivilege(string name) {
    IntPtr token;
    if (!OpenProcessToken(GetCurrentProcess(), 0x28, out token)) throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
    LUID luid;
    if (!LookupPrivilegeValue(null, name, out luid)) throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
    TOKEN_PRIVILEGES state = new TOKEN_PRIVILEGES { PrivilegeCount = 1, Luid = luid, Attributes = 2 };
    if (!AdjustTokenPrivileges(token, false, ref state, (uint)Marshal.SizeOf(typeof(TOKEN_PRIVILEGES)), IntPtr.Zero, IntPtr.Zero)) throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
    int error = Marshal.GetLastWin32Error();
    if (error != 0) throw new System.ComponentModel.Win32Exception(error);
  }
}
"@

function Get-EfiBytes {
  param([string]$Name)
  $size = 4
  $buffer = $null
  $attributes = [uint32]0
  for ($attempt = 0; $attempt -lt 16; $attempt++) {
    $buffer = New-Object byte[] $size
    $ok = [EfiNative]::GetFirmwareEnvironmentVariableEx($Name, $EfiGlobalGuid, $buffer, [uint32]$size, [ref]$attributes)
    $error = [Runtime.InteropServices.Marshal]::GetLastWin32Error()
    if ($ok) { break }
    if ($error -ne 122) { return $null }
    $size = $size * 2
  }
  if (-not $ok) { throw "Firmware variable $Name is larger than $size bytes" }
  $low = [Math]::Max(0, [int]($size / 2))
  $high = $size
  while ($low -lt $high) {
    $mid = [int][Math]::Floor(($low + $high) / 2)
    if ($mid -eq 0) { $mid = 1 }
    $probe = New-Object byte[] $mid
    $attrs = [uint32]0
    $okMid = [EfiNative]::GetFirmwareEnvironmentVariableEx($Name, $EfiGlobalGuid, $probe, [uint32]$mid, [ref]$attrs)
    $errMid = [Runtime.InteropServices.Marshal]::GetLastWin32Error()
    if ($okMid) { $high = $mid } elseif ($errMid -eq 122) { $low = $mid + 1 } else { return $null }
  }
  $exact = New-Object byte[] $low
  $attrs = [uint32]0
  if (-not [EfiNative]::GetFirmwareEnvironmentVariableEx($Name, $EfiGlobalGuid, $exact, [uint32]$low, [ref]$attrs)) {
    throw "Could not read $Name at exact size $low"
  }
  return ,$exact
}

function Test-EfiExists {
  param([string]$Name)
  $buffer = New-Object byte[] 1
  $attributes = [uint32]0
  $ok = [EfiNative]::GetFirmwareEnvironmentVariableEx($Name, $EfiGlobalGuid, $buffer, [uint32]1, [ref]$attributes)
  if ($ok) { return $true }
  $error = [Runtime.InteropServices.Marshal]::GetLastWin32Error()
  if ($error -eq 122) { return $true }
  return $false
}

function Set-EfiBytes {
  param([string]$Name, [byte[]]$Bytes)
  if ($DryRun) {
    Write-Log "dry-run: would write firmware variable $Name ($($Bytes.Length) bytes)"
    return
  }
  $ok = [EfiNative]::SetFirmwareEnvironmentVariableEx($Name, $EfiGlobalGuid, $Bytes, [uint32]$Bytes.Length, 7)
  if (-not $ok) {
    $error = [Runtime.InteropServices.Marshal]::GetLastWin32Error()
    throw "SetFirmwareEnvironmentVariableEx($Name) failed: $error"
  }
}

function Remove-EfiVar {
  param([string]$Name)
  if ($DryRun) { return $true }
  if (-not (Test-EfiExists -Name $Name)) {
    Write-Log "rollback: $Name already absent"
    return $true
  }
  $ok = [EfiNative]::SetFirmwareEnvironmentVariableEx($Name, $EfiGlobalGuid, $null, 0, 0)
  if (-not $ok) { Write-Log "warning: could not delete $Name" }
  return $ok
}

function Remove-BundlePayload {
  param([string]$Bundle)
  foreach ($name in @('payload', 'esp')) {
    $path = Join-Path $Bundle $name
    if (Test-Path -LiteralPath $path) {
      Remove-Item -LiteralPath $path -Recurse -Force
      Write-Log "removed Windows bundle directory after staging copy: $path"
    }
  }
  if ((Test-Path -LiteralPath $Bundle) -and -not (Get-ChildItem -LiteralPath $Bundle -Force | Select-Object -First 1)) {
    Remove-Item -LiteralPath $Bundle -Force
    Write-Log "removed empty Windows bundle directory: $Bundle"
  }
}

function Get-EfiDescription {
  param([byte[]]$Bytes)
  if ($null -eq $Bytes -or $Bytes.Length -lt 8) { return '' }
  $text = New-Object System.Text.StringBuilder
  for ($i = 6; $i + 1 -lt $Bytes.Length; $i += 2) {
    $code = [BitConverter]::ToUInt16($Bytes, $i)
    if ($code -eq 0) { break }
    [void]$text.Append([char]$code)
  }
  return $text.ToString()
}

function Test-ConvertedInstallation {
  param([hashtable]$State)
  if ($State.ContainsKey('espMount') -and $State.espMount) {
    $marker = Join-Path $State.espMount 'anix-install-complete'
    if (Test-Path -LiteralPath $marker -PathType Leaf) {
      Write-Log "reset guard: found $marker"
      return $true
    }
    $entries = Join-Path $State.espMount 'loader\entries'
    if (Test-Path -LiteralPath $entries -PathType Container) {
      $nixosEntries = Get-ChildItem -LiteralPath $entries -Filter '*.conf' -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -ne 'anix-installer.conf' }
      if ($nixosEntries) {
        Write-Log "reset guard: found NixOS loader entries in $entries"
        return $true
      }
    }
  }
  if ($State.ContainsKey('stageMount') -and $State.stageMount) {
    $stageMarker = Join-Path $State.stageMount 'anix\install-complete'
    if (Test-Path -LiteralPath $stageMarker -PathType Leaf) {
      Write-Log "reset guard: found $stageMarker"
      return $true
    }
  }
  try {
    $orderBytes = Get-EfiBytes -Name 'BootOrder'
    if ($null -ne $orderBytes) {
      foreach ($id in (Get-Uint16Array -Bytes $orderBytes)) {
        $name = 'Boot{0:X4}' -f $id
        $bytes = Get-EfiBytes -Name $name
        if ($null -ne $bytes) {
          $description = Get-EfiDescription -Bytes $bytes
          if ($description -match 'Linux Boot Manager|systemd-boot' -and $description -notmatch 'anix') {
            Write-Log "reset guard: found firmware entry $name ($description)"
            return $true
          }
        }
      }
    }
  } catch {
    Write-Log "reset guard: could not inspect firmware entries: $($_.Exception.Message)"
  }
  if ($State.ContainsKey('status') -and $State.status -eq 'armed' -and
    $State.ContainsKey('newBootEntry') -and $State.newBootEntry -and
    -not (Test-EfiExists -Name $State.newBootEntry)) {
    Write-Log "reset guard: installer entry $($State.newBootEntry) was removed after arming"
    return $true
  }
  return $false
}

function Get-InstallerRootPartitions {
  param([hashtable]$State)
  $candidates = @()
  if (-not $State.ContainsKey('diskNumber') -or $null -eq $State.diskNumber) {
    return $candidates
  }
  $upperOffset = $null
  if ($State.ContainsKey('plannedPartitions') -and $null -ne $State.plannedPartitions) {
    foreach ($plan in @($State.plannedPartitions)) {
      if ($null -eq $plan) { continue }
      $planOffset = [uint64]$plan.offset
      if ($planOffset -gt 0 -and ($null -eq $upperOffset -or $planOffset -lt $upperOffset)) {
        $upperOffset = $planOffset
      }
    }
  }
  if ($null -eq $upperOffset) {
    return $candidates
  }
  $c = Get-Partition -DriveLetter C -ErrorAction Stop
  $cEnd = [uint64]$c.Offset + [uint64]$c.Size
  $excluded = @()
  if ($State.ContainsKey('createdPartitions') -and $null -ne $State.createdPartitions) {
    foreach ($partNumber in @($State.createdPartitions)) {
      if ($null -ne $partNumber) { $excluded += [int]$partNumber }
    }
  }
  foreach ($key in @('espPartition', 'stagePartition')) {
    if ($State.ContainsKey($key) -and $null -ne $State[$key]) { $excluded += [int]$State[$key] }
  }
  $linuxFsType = [guid]$LinuxFsTypeGuid
  # Windows storage cmdlets expose GPT type and offset but not the GPT name.
  # The installer creates anix-luks as Linux filesystem type 8300 between C:
  # and the staged ESP, so match that type only inside the journal span.
  foreach ($part in @(Get-Partition -DiskNumber ([int]$State.diskNumber) -ErrorAction SilentlyContinue | Sort-Object Offset)) {
    if ($null -eq $part) { continue }
    $number = [int]$part.PartitionNumber
    if ($excluded -contains $number) { continue }
    if ($part.PSObject.Properties.Name -contains 'DriveLetter' -and $part.DriveLetter) { continue }
    $reserved = $false
    foreach ($flag in @('IsSystem', 'IsBoot', 'IsActive')) {
      if ($part.PSObject.Properties.Name -contains $flag -and [bool]$part.$flag) { $reserved = $true }
    }
    if ($reserved) { continue }
    $partType = ''
    if ($part.PSObject.Properties.Name -contains 'GptType' -and $part.GptType) {
      $partType = [string]$part.GptType
    }
    $isLinuxFs = $false
    if ($partType) {
      try { $isLinuxFs = ([guid]::Parse($partType) -eq $linuxFsType) } catch { $isLinuxFs = $false }
    }
    if (-not $isLinuxFs) { continue }
    $offset = [uint64]$part.Offset
    if ($offset -lt $cEnd -or $offset -ge $upperOffset) { continue }
    $candidates += $part
  }
  return $candidates
}

function Get-CBitLockerStatus {
  $cmd = Get-Command Get-BitLockerVolume -ErrorAction SilentlyContinue
  if ($null -ne $cmd) {
    $vol = $null
    try {
      $vol = Get-BitLockerVolume -MountPoint 'C:' -ErrorAction Stop | Select-Object -First 1
    } catch {
      $vol = $null
    }
    if ($null -ne $vol) {
      $volumeStatus = [string]$vol.VolumeStatus
      $protectionStatus = [string]$vol.ProtectionStatus
      $lockStatus = [string]$vol.LockStatus
      $known = @('FullyDecrypted', 'FullyEncrypted', 'EncryptionInProgress', 'DecryptionInProgress', 'EncryptionPaused', 'DecryptionPaused')
      if ($known -notcontains $volumeStatus) {
        throw "BitLocker: unrecognized volume status '$volumeStatus' for C:"
      }
      if (@('On', 'Off') -notcontains $protectionStatus) {
        throw "BitLocker: unrecognized protection status '$protectionStatus' for C:"
      }
      if (@('Locked', 'Unlocked') -notcontains $lockStatus) {
        throw "BitLocker: unrecognized lock status '$lockStatus' for C:"
      }
      $inProgress = $volumeStatus -match 'InProgress|Paused'
      $locked = $lockStatus -eq 'Locked'
      if ($inProgress -or $locked) {
        throw "BitLocker: C: state is not stable (VolumeStatus=$volumeStatus LockStatus=$lockStatus)"
      }
      return [pscustomobject]@{
        Provider = 'Get-BitLockerVolume'
        VolumeStatus = $volumeStatus
        ProtectionOn = ($protectionStatus -eq 'On')
        Encrypted = ($volumeStatus -ne 'FullyDecrypted')
        InProgress = $inProgress
        Locked = $locked
        ManageBde = $null
      }
    }
  }
  $systemRoot = $env:SystemRoot
  if (-not $systemRoot) { $systemRoot = $env:windir }
  $manageBde = $null
  if ($systemRoot) { $manageBde = Join-Path $systemRoot 'System32\manage-bde.exe' }
  if (-not $manageBde -or -not (Test-Path -LiteralPath $manageBde -PathType Leaf)) {
    throw 'BitLocker: neither Get-BitLockerVolume nor manage-bde.exe is available'
  }
  $exitCode = $null
  $output = @()
  try {
    $output = @(& $manageBde -status C:)
    $exitCode = $LASTEXITCODE
  } catch {
    throw "BitLocker: manage-bde status failed: $($_.Exception.Message)"
  }
  if ($exitCode -ne 0) {
    throw "BitLocker: manage-bde status exited with $exitCode"
  }
  $conversionStatus = $null
  $protectionStatus = $null
  foreach ($line in ($output | ForEach-Object { [string]$_ })) {
    if ($line -match '^\s*Conversion Status:\s*(.+?)\s*$') {
      $conversionStatus = $Matches[1]
    } elseif ($line -match '^\s*Protection Status:\s*(.+?)\s*$') {
      $protectionStatus = $Matches[1]
    }
  }
  if (-not $conversionStatus -or -not $protectionStatus) {
    throw 'BitLocker: manage-bde status output could not be parsed or was localized'
  }
  $conversionMap = @{
    'Fully Decrypted' = 'FullyDecrypted'
    'Fully Encrypted' = 'FullyEncrypted'
    'Used Space Only Encrypted' = 'FullyEncrypted'
    'Encryption in Progress' = 'EncryptionInProgress'
    'Decryption in Progress' = 'DecryptionInProgress'
    'Encryption Paused' = 'EncryptionPaused'
    'Decryption Paused' = 'DecryptionPaused'
  }
  $conversionToken = $conversionStatus.Trim()
  if (-not $conversionMap.ContainsKey($conversionToken)) {
    throw "BitLocker: unrecognized manage-bde conversion status '$conversionToken'"
  }
  $volumeStatus = $conversionMap[$conversionToken]
  $protectionToken = $protectionStatus.Trim()
  $protectionOn = $false
  if ($protectionToken -eq 'Protection On') {
    $protectionOn = $true
  } elseif ($protectionToken -eq 'Protection Off') {
    $protectionOn = $false
  } else {
    throw "BitLocker: unrecognized manage-bde protection status '$protectionToken'"
  }
  $inProgress = $volumeStatus -match 'InProgress|Paused'
  if ($inProgress) {
    throw "BitLocker: C: encryption state is not stable ($volumeStatus)"
  }
  return [pscustomobject]@{
    Provider = 'manage-bde'
    VolumeStatus = $volumeStatus
    ProtectionOn = $protectionOn
    Encrypted = ($volumeStatus -ne 'FullyDecrypted')
    InProgress = $inProgress
    Locked = $false
    ManageBde = $manageBde
  }
}

function Suspend-CBitLockerForResize {
  param([object]$Status, [switch]$DryRun)
  if ($null -eq $Status) {
    throw 'BitLocker: status is required before suspending protection'
  }
  if ($Status.InProgress -or $Status.Locked) {
    throw "BitLocker: cannot suspend protection while C: is busy (VolumeStatus=$($Status.VolumeStatus) Locked=$($Status.Locked))"
  }
  if (-not $Status.Encrypted) {
    Write-Log 'BitLocker: C: fully decrypted; no suspension needed'
    return $false
  }
  if (-not $Status.ProtectionOn) {
    Write-Log 'BitLocker: C: protection already off; no suspension needed'
    return $false
  }
  if ($DryRun) {
    Write-Log 'dry-run: would suspend BitLocker protection on C: for 3 reboots'
    return $false
  }
  if ($Status.Provider -eq 'Get-BitLockerVolume') {
    Suspend-BitLocker -MountPoint 'C:' -RebootCount 3 -ErrorAction Stop
  } else {
    $manageBde = $Status.ManageBde
    if (-not $manageBde -or -not (Test-Path -LiteralPath $manageBde -PathType Leaf)) {
      throw 'BitLocker: manage-bde.exe is not available to suspend protection'
    }
    & $manageBde -protectors -disable C: -RebootCount 3 | Out-Null
    if ($LASTEXITCODE -ne 0) {
      throw "BitLocker: manage-bde suspend exited with $LASTEXITCODE"
    }
  }
  $after = $null
  for ($attempt = 0; $attempt -lt 5; $attempt++) {
    $after = Get-CBitLockerStatus
    if (-not $after.ProtectionOn -and -not $after.InProgress) { break }
    Start-Sleep -Seconds 1
  }
  if ($after.InProgress) {
    throw "BitLocker: C: entered unexpected state after suspend ($($after.VolumeStatus))"
  }
  if ($after.ProtectionOn) {
    throw 'BitLocker: C: protection is still on after suspend'
  }
  Write-Log 'BitLocker: suspended protection on C: for 3 reboots'
  return $true
}

function Resume-CBitLockerProtection {
  param([hashtable]$State)
  if ($null -eq $State -or -not $State.ContainsKey('bitlockerSuspended') -or -not $State.bitlockerSuspended) {
    return
  }
  if ($DryRun) {
    Write-Log 'dry-run: would resume BitLocker protection on C:'
    return
  }
  try {
    $before = Get-CBitLockerStatus
    if ($before.ProtectionOn) {
      Write-Log 'BitLocker: C: protection already on'
      $State.bitlockerSuspended = $false
      return
    }
    if ($before.Provider -eq 'Get-BitLockerVolume') {
      Resume-BitLocker -MountPoint 'C:' -ErrorAction Stop
    } else {
      $manageBde = $before.ManageBde
      if (-not $manageBde -or -not (Test-Path -LiteralPath $manageBde -PathType Leaf)) {
        throw 'manage-bde.exe is not available to resume protection'
      }
      & $manageBde -protectors -enable C: | Out-Null
      if ($LASTEXITCODE -ne 0) {
        throw "manage-bde resume exited with $LASTEXITCODE"
      }
    }
    $after = Get-CBitLockerStatus
    if ($after.ProtectionOn) {
      Write-Log 'BitLocker: resumed protection on C:'
      $State.bitlockerSuspended = $false
    } else {
      Write-Log 'WARNING: BitLocker protection on C: remains off after resume'
    }
  } catch {
    Write-Log "WARNING: could not resume BitLocker protection on C: $($_.Exception.Message)"
  }
}

function Restore-StageState {
  param([hashtable]$State)
  if ($DryRun) {
    Write-Log 'dry-run: would remove created partitions and installer root partition, restore C: size, and restore UEFI variables'
    return $false
  }
  $complete = $true
  try {
    [EfiNative]::EnablePrivilege('SeSystemEnvironmentPrivilege')
  } catch {
    $complete = $false
    Write-Log "rollback could not enable firmware privilege: $($_.Exception.Message)"
  }
  $removePartitions = @()
  if ($State.ContainsKey('createdPartitions') -and $null -ne $State.createdPartitions) {
    foreach ($partNumber in @($State.createdPartitions)) {
      if ($null -ne $partNumber) { $removePartitions += [int]$partNumber }
    }
  }
  if ($State.ContainsKey('plannedPartitions') -and $null -ne $State.plannedPartitions -and
    $State.ContainsKey('diskNumber') -and $null -ne $State.diskNumber) {
    $planDisk = [int]$State.diskNumber
    $diskParts = @(Get-Partition -DiskNumber $planDisk -ErrorAction SilentlyContinue)
    foreach ($plan in @($State.plannedPartitions)) {
      if ($null -eq $plan) { continue }
      $planOffset = [uint64]$plan.offset
      $planSize = [uint64]$plan.size
      $match = $diskParts | Where-Object { [uint64]$_.Offset -eq $planOffset -and [uint64]$_.Size -eq $planSize } | Select-Object -First 1
      if ($null -ne $match) {
        Write-Log "rollback reconciling planned partition at offset $planOffset as partition $($match.PartitionNumber)"
        $removePartitions += [int]$match.PartitionNumber
      }
    }
  }
  if ($removePartitions.Count -gt 0) {
    $diskNumber = [int]$State.diskNumber
    foreach ($number in ($removePartitions | Select-Object -Unique | Sort-Object -Descending)) {
      if ($null -eq $number) { continue }
      $number = [int]$number
      try {
        $existing = Get-Partition -DiskNumber $diskNumber -PartitionNumber $number -ErrorAction SilentlyContinue
        if ($null -ne $existing) {
          $accessPaths = @()
          if ($existing.PSObject.Properties.Name -contains 'AccessPaths') {
            $accessPaths += @($existing.AccessPaths)
          }
          if ($State.ContainsKey('espPartition') -and [int]$State.espPartition -eq $number -and $State.ContainsKey('espMount')) {
            $accessPaths += $State.espMount
          }
          if ($State.ContainsKey('stagePartition') -and [int]$State.stagePartition -eq $number -and $State.ContainsKey('stageMount')) {
            $accessPaths += $State.stageMount
          }
          foreach ($accessPath in ($accessPaths | Where-Object { $_ } | Select-Object -Unique)) {
            try {
              Remove-PartitionAccessPath -DiskNumber $diskNumber -PartitionNumber $number -AccessPath $accessPath -ErrorAction Stop
              Write-Log "rollback removed access path $accessPath"
            } catch {
              Write-Log "rollback could not remove access path $($accessPath): $($_.Exception.Message)"
            }
          }
          try {
            if (Get-Command Dismount-Volume -ErrorAction SilentlyContinue) {
              $existing | Get-Volume -ErrorAction SilentlyContinue | Dismount-Volume -ErrorAction SilentlyContinue
            }
          } catch {}
          Remove-Partition -DiskNumber $diskNumber -PartitionNumber $number -Confirm:$false -ErrorAction Stop
          Write-Log "rollback removed partition $number"
        }
      } catch {
        $complete = $false
        Write-Log "rollback could not remove partition $($number): $($_.Exception.Message)"
      }
    }
  }
  $rootClear = $true
  try {
    $rootParts = @(Get-InstallerRootPartitions -State $State)
    if ($rootParts.Count -eq 0) {
      Write-Log 'rollback: installer root partition already absent'
    } else {
      $diskNumber = [int]$State.diskNumber
      foreach ($rootPart in $rootParts) {
        $number = [int]$rootPart.PartitionNumber
        try {
          $accessPaths = @()
          if ($rootPart.PSObject.Properties.Name -contains 'AccessPaths') {
            $accessPaths += @($rootPart.AccessPaths)
          }
          foreach ($accessPath in ($accessPaths | Where-Object { $_ } | Select-Object -Unique)) {
            try {
              Remove-PartitionAccessPath -DiskNumber $diskNumber -PartitionNumber $number -AccessPath $accessPath -ErrorAction Stop
              Write-Log "rollback removed installer root access path $accessPath"
            } catch {
              Write-Log "rollback could not remove installer root access path $($accessPath): $($_.Exception.Message)"
            }
          }
          try {
            if (Get-Command Dismount-Volume -ErrorAction SilentlyContinue) {
              $rootPart | Get-Volume -ErrorAction SilentlyContinue | Dismount-Volume -ErrorAction SilentlyContinue
            }
          } catch {}
          Remove-Partition -DiskNumber $diskNumber -PartitionNumber $number -Confirm:$false -ErrorAction Stop
          Write-Log "rollback removed installer root partition $number (anix-luks) before C: expansion"
        } catch {
          $complete = $false
          $rootClear = $false
          Write-Log "rollback could not remove installer root partition $($number): $($_.Exception.Message)"
        }
      }
    }
  } catch {
    $complete = $false
    $rootClear = $false
    Write-Log "rollback could not identify installer root partition: $($_.Exception.Message)"
  }
  if ($State.ContainsKey('originalCSize') -and $null -ne $State.originalCSize) {
    if (-not $rootClear) {
      Write-Log 'rollback skipping C: expansion: installer root partition removal failed'
    } else {
      try {
        $original = [uint64]$State.originalCSize
        $cNow = Get-Partition -DriveLetter C
        if ($cNow.Size -lt $original) {
          Resize-Partition -DriveLetter C -Size $original
          Write-Log "rollback restored C: size to $original"
        }
      } catch {
        $complete = $false
        Write-Log "rollback could not restore C: size: $($_.Exception.Message)"
      }
    }
  }
  if ($State.ContainsKey('backup') -and $null -ne $State.backup) {
    try {
      if ($State.ContainsKey('newBootEntry')) {
        if (-not (Remove-EfiVar -Name $State.newBootEntry)) { $complete = $false }
      }
      if ($State.backup.bootOrder) { Set-EfiBytes -Name 'BootOrder' -Bytes ([Convert]::FromBase64String($State.backup.bootOrder)) }
      if ($State.backup.bootNext) { Set-EfiBytes -Name 'BootNext' -Bytes ([Convert]::FromBase64String($State.backup.bootNext)) }
      else {
        if (-not (Remove-EfiVar -Name 'BootNext')) { $complete = $false }
      }
      Write-Log 'rollback restored UEFI boot variables'
    } catch {
      $complete = $false
      Write-Log "rollback failed for UEFI boot variables: $($_.Exception.Message)"
    }
  }
  Resume-CBitLockerProtection -State $State
  return $complete
}

function Convert-PartitionToEfiDevicePath {
  param($Partition)
  $path = '\EFI\BOOT\BOOTX64.EFI'
  $pathBytes = [Text.Encoding]::Unicode.GetBytes($path)
  $fileNodeLength = 4 + $pathBytes.Length + 2
  $stream = New-Object System.IO.MemoryStream
  $writer = New-Object System.IO.BinaryWriter($stream)
  $writer.Write([byte]0x04)
  $writer.Write([byte]0x01)
  $writer.Write([uint16]42)
  $writer.Write([uint32]$Partition.PartitionNumber)
  $writer.Write([uint64]($Partition.Offset / 512))
  $writer.Write([uint64]($Partition.Size / 512))
  $signature = ([guid]::Parse($Partition.Guid)).ToByteArray()
  $writer.Write($signature)
  $writer.Write([byte]0x02)
  $writer.Write([byte]0x02)
  $writer.Write([byte]0x04)
  $writer.Write([byte]0x04)
  $writer.Write([uint16]$fileNodeLength)
  $writer.Write($pathBytes)
  $writer.Write([byte]0)
  $writer.Write([byte]0)
  $writer.Write([byte]0x7f)
  $writer.Write([byte]0xff)
  $writer.Write([byte]0x04)
  $writer.Write([byte]0x00)
  $writer.Flush()
  return ,$stream.ToArray()
}

function New-EfiLoadOption {
  param($Partition, [string]$Description)
  $devicePath = Convert-PartitionToEfiDevicePath -Partition $Partition
  $descBytes = [Text.Encoding]::Unicode.GetBytes($Description)
  $stream = New-Object System.IO.MemoryStream
  $writer = New-Object System.IO.BinaryWriter($stream)
  $writer.Write([uint32]1)
  $writer.Write([uint16]$devicePath.Length)
  $writer.Write($descBytes)
  $writer.Write([byte]0)
  $writer.Write([byte]0)
  $writer.Write([byte[]]$devicePath)
  $writer.Flush()
  return ,$stream.ToArray()
}

function Get-Uint16Array {
  param([byte[]]$Bytes)
  if ($null -eq $Bytes) { return @() }
  $list = @()
  for ($i = 0; $i -lt $Bytes.Length; $i += 2) {
    $list += [BitConverter]::ToUInt16($Bytes, $i)
  }
  return $list
}

function ConvertTo-Uint16Bytes {
  param([uint16[]]$Values)
  $stream = New-Object System.IO.MemoryStream
  $writer = New-Object System.IO.BinaryWriter($stream)
  foreach ($value in $Values) { $writer.Write([uint16]$value) }
  $writer.Flush()
  return ,$stream.ToArray()
}

$state = @{
  status = 'starting'
  started = (Get-Date).ToString('o')
  dryRun = [bool]$DryRun
}
$journalOwned = $false

try {
  New-Item -ItemType Directory -Force -Path $WorkRoot | Out-Null
  if (-not $DryRun) {
    & icacls.exe $WorkRoot /inheritance:r /grant:r '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' 2>&1 | Out-Null
    if ($LASTEXITCODE -ne 0) {
      Write-Log "warning: could not restrict ACL on $WorkRoot (icacls exit $LASTEXITCODE)"
    }
  }
  [EfiNative]::EnablePrivilege('SeSystemEnvironmentPrivilege')
  Write-Log 'firmware privilege enabled'
  if ($Reset) {
    if (-not (Test-Path $JournalPath)) {
      Write-Log 'reset: no journal found'
      exit 0
    }
    $oldState = Get-Content -Raw -Path $JournalPath -Encoding UTF8 | ConvertFrom-Json
    $resetState = @{ status = $oldState.status }
    foreach ($property in $oldState.PSObject.Properties) { $resetState[$property.Name] = $property.Value }
    if (-not $ForceRollback -and (Test-ConvertedInstallation -State $resetState)) {
      Write-Log 'reset refused: detected a completed NixOS installation; pass -Reset -ForceRollback to roll back partitions and EFI'
      exit 1
    }
    if ($ForceRollback) { Write-Log 'rollback forced by -ForceRollback' }
    if (-not (Restore-StageState -State $resetState)) {
      Write-Log "reset failed: rollback incomplete; journal status remains $($oldState.status)"
      exit 1
    }
    Remove-Item -LiteralPath $JournalPath -Force
    Remove-Item -LiteralPath "$JournalPath.tmp" -Force -ErrorAction SilentlyContinue
    Write-Log "reset complete from journal status $($oldState.status)"
    exit 0
  }
  if (-not $DryRun) {
    New-Item -ItemType Directory -Force -Path $BackupDir | Out-Null
  }
  if (Test-Path $JournalPath) {
    $old = Get-Content -Raw -Path $JournalPath -Encoding UTF8 | ConvertFrom-Json
    throw "Refusing to run: journal already exists at $JournalPath (status $($old.status)). Run with -Reset to roll back and clear it before retrying."
  }
  Write-Log "starting stage script dryRun=$DryRun bundle=$BundleRoot"
  $requiredFiles = @(
    'esp\EFI\BOOT\BOOTX64.EFI',
    'esp\EFI\systemd\systemd-bootx64.efi',
    'esp\EFI\anix\vmlinuz',
    'esp\EFI\anix\initrd',
    'esp\loader\loader.conf',
    'esp\loader\entries\anix-installer.conf',
    'payload\anix\nix-store.squashfs',
    'payload\anix\install.json',
    'payload\anix\repo.tar',
    'payload\anix\host_keys.tar',
    'payload\anix\authorized_keys'
  )
  foreach ($relative in $requiredFiles) {
    $required = Join-Path $BundleRoot $relative
    if (-not (Test-Path -LiteralPath $required -PathType Leaf)) { throw "Missing bundle file: $required" }
  }
  Save-Journal $state
  if (-not $DryRun) { $journalOwned = $true }
  Write-Log 'journal initialized'

  $bootOrderBytes = Get-EfiBytes -Name 'BootOrder'
  Write-Log "BootOrder raw length: $($bootOrderBytes.Length)"
  if ($null -eq $bootOrderBytes) { throw 'BootOrder firmware variable not found' }
  $bootNextBytes = Get-EfiBytes -Name 'BootNext'
  Write-Log ("BootNext raw length: " + $(if ($null -eq $bootNextBytes) { 'none' } else { $bootNextBytes.Length }))
  $bootOrder = Get-Uint16Array -Bytes $bootOrderBytes
  Write-Log ("BootOrder ids: " + ($bootOrder -join ','))
  $bootVars = @{}
  foreach ($id in $bootOrder) {
    $name = 'Boot{0:X4}' -f $id
    Write-Log "reading $name"
    $bytes = Get-EfiBytes -Name $name
    Write-Log ("read $name length: " + $(if ($null -eq $bytes) { 'none' } else { $bytes.Length }))
    if ($null -ne $bytes) {
      $bootVars[$name] = [Convert]::ToBase64String($bytes)
    }
  }
  $backup = @{
    bootOrder = [Convert]::ToBase64String($bootOrderBytes)
    bootNext = if ($null -ne $bootNextBytes) { [Convert]::ToBase64String($bootNextBytes) } else { $null }
    bootVars = $bootVars
  }
  $state.backup = $backup
  if (-not $DryRun) {
    $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
    $backupFile = Join-Path $BackupDir "efi-$stamp.json"
    $backup | ConvertTo-Json -Depth 6 | Set-Content -Path $backupFile -Encoding UTF8
    $bcdFile = Join-Path $BackupDir "bcd-$stamp.export"
    & bcdedit.exe /export $bcdFile | Out-Null
    & bcdedit.exe /enum firmware | Out-File -FilePath (Join-Path $BackupDir "firmware-$stamp.txt") -Encoding UTF8
    $state.backupFile = $backupFile
  }
  Write-Log ("BootOrder entries: " + (($bootOrder | ForEach-Object { 'Boot{0:X4}' -f $_ }) -join ','))

  if (-not $DryRun) {
    $running = & wsl.exe --list --running 2>$null
    Write-Log ("Stopping WSL: " + ($running -join ' | '))
    & wsl.exe --shutdown | Out-Null
    Start-Sleep -Seconds 3
    & powercfg.exe /h off | Out-Null
    & reg.exe add 'HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Power' /v HiberbootEnabled /t REG_DWORD /d 0 /f | Out-Null
    try { & defrag.exe C: /X /U | Out-Null } catch { Write-Log "defrag C: /X failed: $($_.Exception.Message)" }
  }

  $c = Get-Partition -DriveLetter C
  $diskNumber = $c.DiskNumber
  $disk = Get-Disk -Number $diskNumber
  if ($disk.PartitionStyle -ne 'GPT') { throw "Disk $diskNumber is not GPT" }
  $supported = $c | Get-PartitionSupportedSize
  $needed = ([uint64]$EspSizeGB + [uint64]$StagingSizeGB) * 1GB + 64MB
  $newSize = [uint64]([Math]::Floor(($c.Size - $needed) / 1MB) * 1MB)
  Write-Log "C: offset=$($c.Offset) size=$($c.Size) min=$($supported.SizeMin) max=$($supported.SizeMax) needed=$needed proposed=$newSize"
  if ($newSize -lt $supported.SizeMin) {
    throw "C: cannot be shrunk enough: proposed $newSize is below supported minimum $($supported.SizeMin); need $needed"
  }

  $partsSize = ([uint64]$EspSizeGB + [uint64]$StagingSizeGB) * 1GB
  $allParts = @(Get-Partition -DiskNumber $diskNumber | Sort-Object Offset)
  $nextPart = $allParts | Where-Object { $_.Offset -gt $c.Offset } | Select-Object -First 1
  $nextStart = if ($null -ne $nextPart) { [uint64]$nextPart.Offset } else { [uint64]$disk.Size }
  $cursor = [uint64]($c.Offset + $newSize)
  $start = [uint64]([Math]::Ceiling($cursor / 1MB) * 1MB)
  if ($start + $partsSize -gt $nextStart) {
    throw "Not enough contiguous free space: start=$start parts=$partsSize next=$nextStart"
  }
  $espOffset = $start
  $stageOffset = $espOffset + ([uint64]$EspSizeGB * 1GB)
  $state.diskNumber = $diskNumber
  $state.originalCSize = [uint64]$c.Size
  $state.createdPartitions = @()
  $state.plannedPartitions = @(
    @{ role = 'esp'; offset = [uint64]$espOffset; size = [uint64]([uint64]$EspSizeGB * 1GB) },
    @{ role = 'stage'; offset = [uint64]$stageOffset; size = [uint64]([uint64]$StagingSizeGB * 1GB) }
  )
  $bitlockerStatus = Get-CBitLockerStatus
  $willSuspendBitLocker = $bitlockerStatus.Encrypted -and $bitlockerStatus.ProtectionOn
  if (-not $DryRun -and $willSuspendBitLocker) {
    $state.bitlockerSuspended = $true
    Save-Journal $state
  }
  if (-not $DryRun) {
    Save-Journal $state
    Suspend-CBitLockerForResize -Status $bitlockerStatus | Out-Null
    Resize-Partition -DriveLetter C -Size $newSize
    Start-Sleep -Seconds 2
    $c = Get-Partition -DriveLetter C
    Write-Log "free span start=$start parts=$partsSize next=$nextStart"
    $espPart = New-Partition -DiskNumber $diskNumber -Offset $espOffset -Size ([uint64]$EspSizeGB * 1GB) -GptType $EspTypeGuid
    $state.espPartition = [int]$espPart.PartitionNumber
    $state.createdPartitions = @([int]$espPart.PartitionNumber)
    Save-Journal $state
    $stagePart = New-Partition -DiskNumber $diskNumber -Offset $stageOffset -Size ([uint64]$StagingSizeGB * 1GB) -GptType $BasicDataGuid
    $state.stagePartition = [int]$stagePart.PartitionNumber
    $state.createdPartitions = @([int]$espPart.PartitionNumber, [int]$stagePart.PartitionNumber)
    Save-Journal $state
    Start-Sleep -Seconds 2
    Format-Volume -Partition $espPart -FileSystem FAT32 -NewFileSystemLabel ANIXESP -Force | Out-Null
    Format-Volume -Partition $stagePart -FileSystem FAT32 -NewFileSystemLabel ANIXSTAGE -Force | Out-Null
    $espMount = Join-Path $WorkRoot 'esp'
    $stageMount = Join-Path $WorkRoot 'stage'
    $state.espMount = $espMount
    $state.stageMount = $stageMount
    Save-Journal $state
    New-Item -ItemType Directory -Force -Path $espMount | Out-Null
    New-Item -ItemType Directory -Force -Path $stageMount | Out-Null
    Add-PartitionAccessPath -InputObject $espPart -AccessPath $espMount
    Add-PartitionAccessPath -InputObject $stagePart -AccessPath $stageMount
    Copy-Item -Path (Join-Path $BundleRoot 'esp\*') -Destination $espMount -Recurse -Force
    Copy-Item -Path (Join-Path $BundleRoot 'payload\*') -Destination $stageMount -Recurse -Force
    $installPath = Join-Path $stageMount 'anix\install.json'
    $install = Get-Content -Raw -Path $installPath -Encoding UTF8 | ConvertFrom-Json
    $install.esp_partition_uuid = $espPart.Guid.ToString().ToLowerInvariant()
    $install.staging_partition_uuid = $stagePart.Guid.ToString().ToLowerInvariant()
    $install.windows_partition_uuid = $c.Guid.ToString().ToLowerInvariant()
    $install.root_partition_uuid = ''
    $install.root_size_gb = $RootSizeGB
    $install.disk_guid = $disk.Guid.ToString().ToLowerInvariant()
    $jsonText = $install | ConvertTo-Json -Depth 10
    [IO.File]::WriteAllText($installPath, $jsonText, (New-Object Text.UTF8Encoding($false)))
    Write-Log "formatted and populated ESP=$($espPart.Guid) staging=$($stagePart.Guid)"
    foreach ($relative in @('EFI\BOOT\BOOTX64.EFI', 'EFI\systemd\systemd-bootx64.efi', 'EFI\anix\vmlinuz', 'EFI\anix\initrd', 'loader\loader.conf', 'loader\entries\anix-installer.conf')) {
      $source = Join-Path $BundleRoot (Join-Path 'esp' $relative)
      $staged = Join-Path $espMount $relative
      if (-not (Test-Path -LiteralPath $staged -PathType Leaf)) { throw "Staged ESP file missing: $staged" }
      if ((Get-Item -LiteralPath $staged).Length -ne (Get-Item -LiteralPath $source).Length) { throw "Staged ESP file size mismatch: $relative" }
    }
    foreach ($name in @('nix-store.squashfs', 'repo.tar', 'host_keys.tar', 'authorized_keys')) {
      $source = Join-Path $BundleRoot "payload\anix\$name"
      $staged = Join-Path $stageMount "anix\$name"
      if (-not (Test-Path -LiteralPath $staged -PathType Leaf)) { throw "Staged payload file missing: $staged" }
      if ((Get-Item -LiteralPath $staged).Length -ne (Get-Item -LiteralPath $source).Length) { throw "Staged payload file size mismatch: $name" }
    }
    $verifyInstall = Get-Content -Raw -Path $installPath -Encoding UTF8 | ConvertFrom-Json
    if ($verifyInstall.esp_partition_uuid -ne $install.esp_partition_uuid -or
      $verifyInstall.staging_partition_uuid -ne $install.staging_partition_uuid -or
      $verifyInstall.root_size_gb -ne $RootSizeGB) {
      throw 'Staged install.json verification failed'
    }
    Write-Log "verified staged copy"
  } else {
    Suspend-CBitLockerForResize -Status $bitlockerStatus -DryRun | Out-Null
    Write-Log "dry-run: would Resize-Partition C: to $newSize"
    $espPart = [pscustomobject]@{
      PartitionNumber = 99
      Offset = [uint64]$espOffset
      Size = [uint64]($EspSizeGB * 1GB)
      Guid = [guid]::NewGuid().ToString()
    }
    Write-Log "dry-run: would create ESP/staging partitions at offsets $espOffset/$stageOffset"
  }

  $usedIds = @{}
  foreach ($id in $bootOrder) { $usedIds[[int]$id] = $true }
  $newId = -1
  for ($candidate = 0; $candidate -le 255; $candidate++) {
    if ($usedIds.ContainsKey($candidate)) { continue }
    $name = 'Boot{0:X4}' -f $candidate
    if (-not (Test-EfiExists -Name $name)) { $newId = $candidate; break }
  }
  if ($newId -lt 0) { throw 'No free Boot#### firmware variable id found' }
  $newName = 'Boot{0:X4}' -f $newId
  $entryBytes = New-EfiLoadOption -Partition $espPart -Description 'anix-installer'
  Write-Log "new UEFI entry $newName ($($entryBytes.Length) bytes) points to ESP $($espPart.Guid)"
  $newOrder = @($bootOrder) + @([uint16]$newId)
  $state.newBootEntry = $newName
  $state.newBootId = $newId
  $state.bootOrderBytes = [Convert]::ToBase64String((ConvertTo-Uint16Bytes -Values $newOrder))
  $state.bootNextBytes = [Convert]::ToBase64String((ConvertTo-Uint16Bytes -Values @([uint16]$newId)))

  if (-not $DryRun) {
    $state.status = 'arming'
    Save-Journal $state
    Set-EfiBytes -Name $newName -Bytes $entryBytes
    Set-EfiBytes -Name 'BootOrder' -Bytes (ConvertTo-Uint16Bytes -Values $newOrder)
    Set-EfiBytes -Name 'BootNext' -Bytes (ConvertTo-Uint16Bytes -Values @([uint16]$newId))
    $state.status = 'armed'
    Save-Journal $state
    Write-Log "armed one-shot boot to $newName; rebooting"
    Start-Sleep -Seconds 2
    Remove-BundlePayload -Bundle $BundleRoot
    Restart-Computer -Force
  } else {
    $state.status = 'dry-run'
    Write-Log "dry-run complete; no changes made"
  }
}
catch {
  $state.status = 'failed'
  $state.error = $_.Exception.Message
  Write-Log "ERROR: $($_.Exception.Message)"
  if ($journalOwned -and -not $DryRun) {
    Restore-StageState -State $state
    try { Save-Journal $state } catch {}
  } else {
    Write-Log 'journal not modified by this run'
  }
  exit 1
}
