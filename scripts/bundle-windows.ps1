# Đóng gói Dev Hub cho Windows x64: dist\DevHub\ (devhub.exe + devhub-helper.exe + runtime CEF) + zip.
# Runtime CEF lấy thẳng từ thư mục CEF đã tải (.cef\<ver>\cef_windows_*, chỗ có libcef.dll) — không dựa vào việc
# build.rs của cef-dll-sys chép ra target\<profile> (trên CI thư mục đó không có DLL nào ⇒ exe chết 0xC0000135).
# Dùng: powershell -File scripts\bundle-windows.ps1        ($env:DEBUG=1 ⇒ bản debug cho nhanh)
$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..')
$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.*)"' | Select-Object -First 1).Matches[0].Groups[1].Value
if ($env:DEBUG -eq '1') { cargo build --bins; $out = 'target\debug' }
else {
  # Như bundle-macos.sh: đường dẫn crate trong panic không được mang tên user máy build lên GitHub.
  $env:RUSTFLAGS = "$env:RUSTFLAGS --remap-path-prefix=$env:USERPROFILE=~"
  cargo build --release --bins; $out = 'target\release'
}
if ($LASTEXITCODE -ne 0) { throw "cargo build lỗi ($LASTEXITCODE)" }
$app = 'dist\DevHub'
if (Test-Path $app) { Remove-Item -Recurse -Force $app }
New-Item -ItemType Directory -Force $app | Out-Null
Copy-Item "$out\devhub.exe", "$out\devhub-helper.exe" $app
$dll = Get-ChildItem .cef -Recurse -Filter libcef.dll -ErrorAction SilentlyContinue | Where-Object { $_.FullName -match 'cef_windows' } |
  Sort-Object LastWriteTime -Descending | Select-Object -First 1
if (-not $dll) { throw 'không thấy libcef.dll trong .cef — chạy cargo build trước (build.rs tải CEF)' }
$cef = $dll.DirectoryName
# libcef.dll, chrome_elf.dll, d3dcompiler/libEGL/libGLESv2, vk_swiftshader…, *.pak, icudtl.dat, v8_context_snapshot.bin.
Get-ChildItem $cef -File | Where-Object { $_.Extension -in '.dll', '.pak', '.dat', '.bin', '.json' -and $_.Name -ne 'archive.json' } | Copy-Item -Destination $app
$loc = @("$cef\locales", (Join-Path (Split-Path $cef) 'Resources\locales')) | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $loc) { throw "thiếu thư mục locales cạnh $cef" }
Copy-Item -Recurse $loc $app
if (-not (Test-Path "$app\libcef.dll")) { throw 'thiếu libcef.dll trong gói' }
$zip = "dist\DevHub-$version-windows-x64.zip"
if (Test-Path $zip) { Remove-Item $zip }
Compress-Archive -Path $app -DestinationPath $zip
$mb = [math]::Round((Get-Item $zip).Length / 1MB)
Write-Output "app: $app, zip: $zip ($mb MB)"
