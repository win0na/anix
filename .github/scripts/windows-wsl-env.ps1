$ErrorActionPreference = 'Stop'
$path = Join-Path $env:USERPROFILE '.wslconfig'
@('[wsl2]', 'memory=12GB', 'processors=2', 'swap=4GB', 'networkingMode=nat', 'dnsTunneling=true') | Set-Content -LiteralPath $path -Encoding ascii
wsl --shutdown
if ($LASTEXITCODE -ne 0) { Write-Warning "wsl --shutdown returned $LASTEXITCODE; no distribution was running" }

New-Item -ItemType Directory -Force -Path 'D:\anix' | Out-Null
New-Item -ItemType Directory -Force -Path 'D:\anix-temp' | Out-Null
$local = Join-Path $env:LOCALAPPDATA 'anix'
if (-not (Test-Path -LiteralPath $local)) {
  New-Item -ItemType Junction -Path $local -Target 'D:\anix' | Out-Null
}
"TEMP=D:\anix-temp" | Out-File -FilePath $env:GITHUB_ENV -Encoding utf8 -Append
"TMP=D:\anix-temp" | Out-File -FilePath $env:GITHUB_ENV -Encoding utf8 -Append
Get-PSDrive -Name C,D | Format-Table Name,Used,Free
