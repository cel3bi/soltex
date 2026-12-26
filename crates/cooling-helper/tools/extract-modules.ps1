# Copies the signed PawnIO modules out of the LibreHardwareMonitorLib 0.9.6 package into ..\modules.
# Nothing is executed or loaded into a driver: the assembly is only opened to read its resources.
#   powershell -ExecutionPolicy Bypass -File extract-modules.ps1 [-Library <LibreHardwareMonitorLib.dll>]
param(
    [string]$Library = "$env:USERPROFILE\.nuget\packages\librehardwaremonitorlib\0.9.6\runtimes\win-x64\lib\net472\LibreHardwareMonitorLib.dll",
    [string]$Output = (Join-Path $PSScriptRoot '..\modules')
)
$ErrorActionPreference = 'Stop'
if (-not (Test-Path -LiteralPath $Library)) { throw "The library is not in the NuGet cache: $Library" }
if (-not (Test-Path -LiteralPath $Output)) { New-Item -ItemType Directory -Path $Output | Out-Null }
$assembly = [Reflection.Assembly]::ReflectionOnlyLoadFrom((Resolve-Path -LiteralPath $Library).Path)
$modules = 'LpcIO', 'IntelMSR', 'AMDFamily17', 'AMDFamily10'
$sums = foreach ($module in $modules) {
    $stream = $assembly.GetManifestResourceStream("LibreHardwareMonitor.Resources.PawnIo.$module.bin")
    if ($null -eq $stream) { throw "The library has no $module module." }
    $memory = New-Object IO.MemoryStream
    $stream.CopyTo($memory)
    $stream.Dispose()
    $bytes = $memory.ToArray()
    [IO.File]::WriteAllBytes((Join-Path $Output "$module.bin"), $bytes)
    $sha = [Security.Cryptography.SHA256]::Create()
    '{0}  {1}.bin' -f (($sha.ComputeHash($bytes) | ForEach-Object { $_.ToString('x2') }) -join ''), $module
}
[IO.File]::WriteAllText((Join-Path $Output 'SHA256SUMS'), (($sums -join "`n") + "`n"))
$sums
