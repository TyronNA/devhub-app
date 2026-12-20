# Đóng gói Dev Hub cho Windows x64: dist\DevHub\ (devhub.exe + devhub-helper.exe + runtime CEF) + zip.
# build.rs của cef-dll-sys đã chép runtime CEF cạnh exe trong target\<profile>; ở đây chỉ nhặt đúng các file chạy cần.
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
# libcef.dll, chrome_elf.dll, d3dcompiler/libEGL/libGLESv2, vk_swiftshader…, *.pak, icudtl.dat, v8_context_snapshot.bin.
Get-ChildItem $out -File | Where-Object { $_.Extension -in '.dll', '.pak', '.dat', '.bin' } | Copy-Item -Destination $app
if (-not (Test-Path "$out\locales")) { throw "thiếu $out\locales — build.rs của cef-dll-sys chưa chép runtime CEF" }
Copy-Item -Recurse "$out\locales" $app
if (-not (Test-Path "$app\libcef.dll")) { throw 'thiếu libcef.dll trong gói' }
$zip = "dist\DevHub-$version-windows-x64.zip"
if (Test-Path $zip) { Remove-Item $zip }
Compress-Archive -Path $app -DestinationPath $zip
$mb = [math]::Round((Get-Item $zip).Length / 1MB)
Write-Output "app: $app, zip: $zip ($mb MB)"
