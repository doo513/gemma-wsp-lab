param([switch]$TestOnly, [switch]$BrowserProbe, [switch]$Dev, [switch]$Acceptance, [switch]$Benchmark, [switch]$PerformanceProbe)
$ErrorActionPreference = 'Stop'
Push-Location (Split-Path $PSScriptRoot -Parent)
try {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio/Installer/vswhere.exe'
    $vs = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    if (!$vs) { throw 'Install Visual Studio C++ Build Tools.' }
    Import-Module (Join-Path $vs 'Common7/Tools/Microsoft.VisualStudio.DevShell.dll')
    Enter-VsDevShell -VsInstallPath $vs -DevCmdArguments '-arch=x64 -host_arch=x64' -SkipAutomaticLocation
    $env:Path = "$env:USERPROFILE/.cargo/bin;$vs/Common7/IDE/CommonExtensions/Microsoft/CMake/CMake/bin;$env:Path"
    $env:CARGO_TARGET_DIR = Join-Path $env:LOCALAPPDATA 'AiriCompanionBuild'
    $toolsDir = Join-Path $env:CARGO_TARGET_DIR 'tools'
    if (!$env:LIBCLANG_PATH) {
        $env:LIBCLANG_PATH = Join-Path $toolsDir 'clang/native'
        if (!(Test-Path "$env:LIBCLANG_PATH/libclang.dll")){
            python -m pip install --target $toolsDir libclang==18.1.1
            if ($LASTEXITCODE) { throw 'libclang installation failed' }
        }
    }
    # Fixed SIMD target for the Ryzen 7 8845HS and compatible x64 processors.
    $env:CMAKE_C_FLAGS_RELEASE = '/O2 /DNDEBUG /MD /utf-8'
    $env:CMAKE_CXX_FLAGS_RELEASE = '/O2 /DNDEBUG /MD /utf-8'
    $env:GGML_NATIVE = 'OFF'
    $env:GGML_AVX = 'ON'
    $env:GGML_AVX2 = 'ON'
    $env:GGML_FMA = 'ON'
    $env:GGML_F16C = 'ON'
    Remove-Item Env:WHISPER_DONT_GENERATE_BINDINGS -ErrorAction SilentlyContinue
    $model = 'src-tauri/models/ggml-small-q5_1.bin'
    $hash = 'ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb'
    if (!(Test-Path $model)) {
        New-Item -ItemType Directory -Force 'src-tauri/models' | Out-Null
        curl.exe --fail --location --retry 2 'https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small-q5_1.bin' -o "$model.part"
        if ($LASTEXITCODE -or (Get-FileHash "$model.part").Hash -ne $hash) { throw 'Whisper model download failed' }
        Move-Item -LiteralPath "$model.part" -Destination $model
    }
    if ((Get-FileHash $model).Hash -ne $hash) { throw 'Unexpected Whisper model checksum' }
    if ($Benchmark) {
        $env:VITE_AIRI_BENCHMARK = '1'
        $configPath = Join-Path $env:CARGO_TARGET_DIR 'runtime-benchmark.conf.json'
        Set-Content -LiteralPath $configPath -Encoding utf8 -Value '{"identifier":"com.local.airi-companion.runtimebench","app":{"windows":[{"title":"AIRI runtime benchmark","width":1060,"height":700,"visible":false}]}}'
        & ./node_modules/.bin/tauri.cmd build --target x86_64-pc-windows-msvc --no-bundle --features runtime-benchmark --config $configPath
    } elseif ($BrowserProbe) {
        cargo test --manifest-path src-tauri/Cargo.toml --locked --release --target x86_64-pc-windows-msvc browser_media_bridge -- --ignored --nocapture --test-threads=1
    } elseif ($PerformanceProbe) {
        cargo test --manifest-path src-tauri/Cargo.toml --locked --release --target x86_64-pc-windows-msvc journal::performance:: -- --ignored --nocapture --test-threads=1
    } elseif ($TestOnly) {
        cargo test --manifest-path src-tauri/Cargo.toml --release --target x86_64-pc-windows-msvc
    } elseif ($Acceptance) {
        $acceptConfig = Join-Path $env:CARGO_TARGET_DIR 'acceptance.conf.json'
        Set-Content -LiteralPath $acceptConfig -Encoding utf8 -Value '{"identifier":"com.local.airi-companion.acceptance"}'
        & ./node_modules/.bin/tauri.cmd build --target x86_64-pc-windows-msvc --no-bundle --config $acceptConfig
    } elseif ($Dev) {
        & ./node_modules/.bin/tauri.cmd dev
    } else {
        & ./node_modules/.bin/tauri.cmd build --target x86_64-pc-windows-msvc
    }
    if ($LASTEXITCODE) { throw 'Build failed' }
    if ($Benchmark) {
        $release = Join-Path $env:CARGO_TARGET_DIR 'x86_64-pc-windows-msvc/release'
        Copy-Item -LiteralPath (Join-Path $release 'airi-companion.exe') -Destination (Join-Path $release 'airi-runtime-bench.exe') -Force
    } elseif ($Acceptance) {
        $release = Join-Path $env:CARGO_TARGET_DIR 'x86_64-pc-windows-msvc/release'
        Copy-Item -LiteralPath (Join-Path $release 'airi-companion.exe') -Destination (Join-Path $release 'airi-companion-acceptance.exe') -Force
    } elseif (!$TestOnly -and !$Dev -and !$BrowserProbe -and !$PerformanceProbe) {
        $config = Get-Content -Raw -Encoding utf8 'src-tauri/tauri.conf.json' | ConvertFrom-Json
        $installer = "$($config.productName)_$($config.version)_x64-setup.exe"
        $bundle = 'x86_64-pc-windows-msvc/release/bundle/nsis'
        $built = Join-Path $env:CARGO_TARGET_DIR "$bundle/$installer"
        $delivery = New-Item -ItemType Directory -Force (Join-Path 'src-tauri/target' $bundle)
        $delivered = Join-Path $delivery.FullName $installer
        Copy-Item -LiteralPath $built -Destination $delivered -Force
        if ((Get-FileHash -LiteralPath $built).Hash -ne (Get-FileHash -LiteralPath $delivered).Hash) {
            throw 'Installer copy failed checksum verification'
        }
    }
} finally { Pop-Location }
