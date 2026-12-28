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

function Write-Log {
  param([string]$Message)
  $line = '{0:o} {1}' -f (Get-Date), $Message
  Add-Content -Path $LogPath -Value $line -Encoding UTF8
  Write-Output $line
}

function Save-Journal {
  param([hashtable]$State)
  $State | ConvertTo-Json -Depth 8 | Set-Content -Path $JournalPath -Encoding UTF8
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
  $payload = Join-Path $Bundle 'payload'
  if (Test-Path -LiteralPath $payload) {
    Remove-Item -LiteralPath $payload -Recurse -Force
    Write-Log "removed Windows bundle payload after staging copy: $payload"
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

function Restore-StageState {
  param([hashtable]$State)
  if ($DryRun) {
    Write-Log 'dry-run: would remove created partitions, restore C: size, and restore UEFI variables'
    return $false
  }
  $complete = $true
  try {
    [EfiNative]::EnablePrivilege('SeSystemEnvironmentPrivilege')
  } catch {
    $complete = $false
    Write-Log "rollback could not enable firmware privilege: $($_.Exception.Message)"
  }
  if ($State.ContainsKey('createdPartitions') -and $null -ne $State.createdPartitions) {
    $diskNumber = [int]$State.diskNumber
    foreach ($partNumber in (@($State.createdPartitions) | Sort-Object -Descending)) {
      if ($null -eq $partNumber) { continue }
      $number = [int]$partNumber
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
  if ($State.ContainsKey('originalCSize') -and $null -ne $State.originalCSize) {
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

try {
  New-Item -ItemType Directory -Force -Path $WorkRoot | Out-Null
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
    $resetState.status = 'reset'
    $resetState | ConvertTo-Json -Depth 8 | Set-Content -Path $JournalPath -Encoding UTF8
    Write-Log "reset complete from journal status $($oldState.status)"
    exit 0
  }
  if (-not $DryRun) {
    New-Item -ItemType Directory -Force -Path $BackupDir | Out-Null
  }
  if (Test-Path $JournalPath) {
    $old = Get-Content -Raw -Path $JournalPath -Encoding UTF8 | ConvertFrom-Json
    if ($old.status -in @('armed', 'complete')) {
      throw "Refusing to run: journal status is $($old.status). Run with -Reset to restore C: and partitions before retrying."
    }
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
  $state.diskNumber = $diskNumber
  $state.originalCSize = [uint64]$c.Size
  $state.createdPartitions = @()
  if (-not $DryRun) {
    Save-Journal $state
    Resize-Partition -DriveLetter C -Size $newSize
    Start-Sleep -Seconds 2
    $c = Get-Partition -DriveLetter C
    $allParts = @(Get-Partition -DiskNumber $diskNumber | Sort-Object Offset)
    $nextPart = $allParts | Where-Object { $_.Offset -gt $c.Offset } | Select-Object -First 1
    $nextStart = if ($null -ne $nextPart) { [uint64]$nextPart.Offset } else { [uint64]$disk.Size }
    $cursor = [uint64]($c.Offset + $c.Size)
    $start = [uint64]([Math]::Ceiling($cursor / 1MB) * 1MB)
    if ($start + $partsSize -gt $nextStart) {
      throw "Not enough contiguous free space: start=$start parts=$partsSize next=$nextStart"
    }
    Write-Log "free span start=$start parts=$partsSize next=$nextStart"
  } else {
    Write-Log "dry-run: would Resize-Partition C: to $newSize"
    $cursor = [uint64]($c.Offset + $newSize)
    $start = [uint64]([Math]::Ceiling($cursor / 1MB) * 1MB)
  }

  $espOffset = $start
  $stageOffset = $espOffset + ([uint64]$EspSizeGB * 1GB)

  if (-not $DryRun) {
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
    Save-Journal $state
    Write-Log "dry-run complete; no changes made"
  }
}
catch {
  $state.status = 'failed'
  $state.error = $_.Exception.Message
  Write-Log "ERROR: $($_.Exception.Message)"
  if (-not $DryRun) {
    Restore-StageState -State $state
  }
  try { Save-Journal $state } catch {}
  exit 1
}
