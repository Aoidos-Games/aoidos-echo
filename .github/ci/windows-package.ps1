#Requires -Version 7.3
[CmdletBinding()]
param(
    [Parameter(Mandatory)] [string] $Tag,
    [string] $WixPath = 'wix',
    [string] $StageDir = 'target/release-package',
    [string] $OutputDir = 'target/windows-release'
)

$ErrorActionPreference = 'Stop'
if ($Tag -cnotmatch '\Av([0-9]+\.[0-9]+\.[0-9]+)\z') {
    throw 'Expected a numeric release tag of the form vX.Y.Z'
}
$version = $Matches[1]
$desktop = (Get-Item -LiteralPath (Join-Path $StageDir 'aoidos-echo')).FullName
$cli = (Get-Item -LiteralPath (Join-Path $StageDir 'aoidos-echo-cli')).FullName
$msiName = 'Aoidos-Echo-windows-x64.msi'
$zipName = 'Aoidos-Echo-CLI-windows-x64.zip'

function Assert-PackageFiles([string] $Source, [string] $Extracted) {
    $expected = @(Get-ChildItem -LiteralPath $Source -File -Recurse -Force)
    $actual = @(Get-ChildItem -LiteralPath $Extracted -File -Recurse -Force)
    if (!$expected.Count -or $actual.Count -ne $expected.Count) {
        throw "File count mismatch in $Extracted ($($actual.Count) vs $($expected.Count))"
    }
    foreach ($file in $expected) {
        $relative = [IO.Path]::GetRelativePath($Source, $file.FullName)
        $other = Join-Path $Extracted $relative
        if ((Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash -ne
            (Get-FileHash -LiteralPath $other -Algorithm SHA256).Hash) {
            throw "SHA-256 mismatch for $relative"
        }
    }
    Write-Host "Verified $($expected.Count) files in $Extracted"
}

function Test-PackageCommand([string] $Path, [string] $Argument, [int] $TimeoutSeconds = 60) {
    $started = Start-Process -FilePath $Path -ArgumentList $Argument -WindowStyle Hidden -PassThru
    try {
        if (!$started.WaitForExit($TimeoutSeconds * 1000)) {
            # 只结束本次检查启动的进程树，避免残留程序占用解包目录。
            if (!$started.HasExited) {
                $started.Kill($true)
                $null = $started.WaitForExit(5000)
            }
            throw "Command timed out after $TimeoutSeconds seconds ($Path $Argument)"
        }
        if ($started.ExitCode -ne 0) { throw "Command failed ($($started.ExitCode)) $Path $Argument" }
        Write-Host "Passed $Path $Argument"
    } finally {
        $started.Dispose()
    }
}

# 目标可能尚不存在，逐级展开已存在的目录链接后再判断是否会把临时文件打进包。
function Resolve-PackageDirectory([IO.DirectoryInfo] $Directory) {
    if (!$Directory.Parent) { return $Directory.FullName }
    if ($Directory.Exists -and $Directory.LinkTarget) {
        return Resolve-PackageDirectory ($Directory.ResolveLinkTarget($true))
    }
    return Join-Path (Resolve-PackageDirectory $Directory.Parent) $Directory.Name
}

$output = [IO.Path]::TrimEndingDirectorySeparator([IO.Path]::GetFullPath($OutputDir, $PWD.Path))
if (Test-Path -LiteralPath $output) { throw "Output already exists ($output)" }
$resolvedOutput = Resolve-PackageDirectory $output
foreach ($source in @($desktop, $cli)) {
    $prefix = (Resolve-PackageDirectory $source) + [IO.Path]::DirectorySeparatorChar
    if ($resolvedOutput.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)) {
        throw "Output must be outside the staged package ($source)"
    }
}
$parent = [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($output))
# 将两个成品放在同卷的独立目录，验收完成后一次移交。并发写入者不能覆盖先到的目录。
$name = 'echo-package-' + [IO.Path]::GetRandomFileName()
$work = New-Item -ItemType Directory -Path (Join-Path $parent.FullName $name)
try {
    $msi = Join-Path $work.FullName $msiName
    $zip = Join-Path $work.FullName $zipName
    $product = Join-Path $PSScriptRoot 'windows-product.wxs'
    & $WixPath build $product -arch x64 -d "EchoVersion=$version" -d "DesktopRoot=$desktop" -o $msi
    if ($LASTEXITCODE) { throw "WiX build failed ($LASTEXITCODE)" }
    [IO.Compression.ZipFile]::CreateFromDirectory($cli, $zip, [IO.Compression.CompressionLevel]::Optimal, $true)
    foreach ($artifact in @($msi, $zip)) {
        $bytes = (Get-Item -LiteralPath $artifact).Length
        Write-Host "$artifact ($([math]::Round($bytes / 1MB, 1)) MiB compressed)"
        if ($bytes -gt 150MB) { throw "$artifact exceeds 150 MiB compressed artifact budget" }
        if ($bytes -lt 50MB) { Write-Host 'Notice: below 50 MiB target. No padding is added.' }
    }

    # 仅做管理解包。解包目录与输入分开，避免把原文件当作解包结果。
    $msiSmoke = Join-Path $work.FullName 'msi'
    $arguments = '/a "{0}" /qn TARGETDIR="{1}"' -f $msi, $msiSmoke
    Test-PackageCommand (Join-Path $env:SystemRoot 'System32/msiexec.exe') $arguments -TimeoutSeconds 180
    $apps = @(Get-ChildItem -LiteralPath $msiSmoke -Recurse -File -Filter 'aoidos-echo.exe')
    if ($apps.Count -ne 1) { throw 'Expected one desktop launcher in the MSI' }
    Assert-PackageFiles $desktop $apps[0].DirectoryName
    Test-PackageCommand $apps[0].FullName '--version'

    $cliSmoke = Join-Path $work.FullName 'cli'
    [IO.Compression.ZipFile]::ExtractToDirectory($zip, $cliSmoke)
    $cliRoot = Join-Path $cliSmoke 'aoidos-echo-cli'
    Assert-PackageFiles $cli $cliRoot
    Test-PackageCommand (Join-Path $cliRoot 'aoidos-echo-cli.exe') 'models'

    foreach ($root in @($apps[0].DirectoryName, $cliRoot)) {
        foreach ($engine in 'asr', 'llm') {
            $worker = Join-Path $root "sdk/aoidos-sdk-$engine-worker-win-x64/bin/aoidos-$engine-worker.exe"
            Test-PackageCommand $worker '--self-test'
        }
    }

    $ready = New-Item -ItemType Directory -Path (Join-Path $work.FullName 'ready')
    Move-Item -LiteralPath $msi, $zip -Destination $ready.FullName
    [IO.Directory]::Move($ready.FullName, $output)
} finally {
    # 只清理本次创建的临时目录，保留已经移出的成品。
    $work.Refresh()
    if ($work.Parent.FullName -eq $parent.FullName -and $work.Name -eq $name -and !$work.LinkTarget) {
        Remove-Item -LiteralPath $work.FullName -Recurse -Force
    }
}
