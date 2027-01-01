# 配布用ZIPを dist フォルダに作る。
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
Set-Location $root
& "$PSScriptRoot\fetch-models.ps1"
cargo build --release --locked
if ($LASTEXITCODE -ne 0) { throw 'ビルドに失敗しました' }
$ver = (Select-String -Path Cargo.toml -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
$name = "re-otomoji-$ver-windows-x64"
$out = Join-Path $root "dist\$name"
if (Test-Path $out) { Remove-Item -Recurse -Force $out }
New-Item -ItemType Directory -Force $out | Out-Null
Copy-Item target\release\re-otomoji.exe, README.md, SECURITY.md, THIRD_PARTY.md, LICENSE $out
Copy-Item -Recurse docs $out
# 組み込んだライブラリのライセンス全文を集める
New-Item -ItemType Directory -Force "$out\licenses" | Out-Null
Copy-Item licenses\* "$out\licenses"
$src = Get-ChildItem "$(if ($env:CARGO_HOME) { $env:CARGO_HOME } else { "$env:USERPROFILE\.cargo" })\registry\src" -Directory
$text = foreach ($l in (cargo tree --locked -e normal --prefix none -f '{p}|{l}' | Sort-Object -Unique)) {
  if ($l -notmatch '^(\S+) v(\S+?)(?: \(.*\))?\|(.*)$' -or $Matches[1] -eq 're-otomoji') { continue }
  $n, $v, $lic = $Matches[1], $Matches[2], $Matches[3]
  "==== $n $v ($lic) ===="
  foreach ($d in $src) {
    Get-ChildItem "$($d.FullName)\$n-$v" -File -ErrorAction SilentlyContinue |
      Where-Object Name -Match '^(LICEN[CS]E|COPYING|NOTICE)' | ForEach-Object { Get-Content $_.FullName -Raw -Encoding UTF8 }
  }
}
$text | Out-File -Encoding utf8 "$out\licenses\RUST-LIBRARIES.txt"
foreach ($d in 'final', 'partial', 'speaker', 'vad') { Copy-Item -Recurse "models\$d" "$out\models\$d" }
$zip = "$out.zip"
if (Test-Path $zip) { Remove-Item -Force $zip }
# Compress-Archive は大きなファイルで遅いため、Windows付属の tar を使う
& "$env:SystemRoot\System32\tar.exe" -a -c -f $zip -C (Join-Path $root 'dist') $name
if ($LASTEXITCODE -ne 0) { throw 'ZIPの作成に失敗しました' }
$hash = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
"$hash  $name.zip" | Out-File -Encoding ascii "$zip.sha256"
"作成しました: $zip"
"SHA-256: $hash"
