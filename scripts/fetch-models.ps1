# 音声モデルをダウンロードし、SHA-256を照合して models フォルダに置く。
# 開発者がビルド前に一度だけ実行する。配布ZIPにはモデルを同梱するため、利用者には不要。
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$haas = 'https://huggingface.co/csukuangfj/sherpa-onnx-nemo-haas-ja-v1.0-int8/resolve/590e659cbb14dc72b709fb0d41a5a7239e9239f3'
$reazon = 'https://huggingface.co/reazon-research/reazonspeech-k2-v2/resolve/291488c8151be24d7da4bf7af26e533fad96e407'
$sherpa = 'https://github.com/k2-fsa/sherpa-onnx/releases/download'
# 保存先 | SHA-256 | 取得元 (src/models.rs の MANIFEST と揃える)
$files = @(
  "final/encoder.int8.onnx|3c9223f05eb8fb24901709c8b56cfe56459fa01f6702c824085ca16fd979e16f|$haas/encoder.int8.onnx"
  "final/decoder.int8.onnx|908f927904f173b887df5c8b856a0111b813371f92971084ec8bc1eaff996dfa|$haas/decoder.int8.onnx"
  "final/joiner.int8.onnx|bbd7583a0cad71cc5314d2076057cf7a36de62f9298f708211d9584a6dbbf196|$haas/joiner.int8.onnx"
  "final/tokens.txt|ec78b13c5d9f156cf0d5fdbd6b5aec5785680f319c92630c11d5d11b14b83a84|$haas/tokens.txt"
  "partial/encoder.int8.onnx|2c7bd08a8a99f9ddd0d9e458456577b1f6279214e51426f114f9eced44c54e1d|$reazon/encoder-epoch-99-avg-1.int8.onnx"
  "partial/decoder.onnx|58b18211ae06265466bfa17172dab574df94f76c8bcb61a3640c28ba860e4124|$reazon/decoder-epoch-99-avg-1.onnx"
  "partial/joiner.int8.onnx|49cc7ea1d3d35a40a27442db5e89996da64bf0e683a903dce76e99e57a12e4de|$reazon/joiner-epoch-99-avg-1.int8.onnx"
  "partial/tokens.txt|2c3ac659818a48a0c04010e0593bbc4d7c8a24a054340b01131499c05fd52def|$reazon/tokens.txt"
  "speaker/campplus.onnx|53cab20ba8f2eb2f6e2d89ecc18e88ef3222169b61b4419cbc13666744a4574b|$sherpa/speaker-recongition-models/3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx"
  "vad/silero_vad.onnx|9e2449e1087496d8d4caba907f23e0bd3f78d91fa552479bb9c23ac09cbb1fd6|$sherpa/asr-models/silero_vad.onnx"
)
$root = Join-Path (Split-Path $PSScriptRoot) 'models'
foreach ($f in $files) {
  $rel, $want, $url = $f.Split('|')
  $dst = Join-Path $root $rel
  if ((Test-Path $dst) -and (Get-FileHash $dst -Algorithm SHA256).Hash -eq $want) { "OK      $rel"; continue }
  New-Item -ItemType Directory -Force (Split-Path $dst) | Out-Null
  "GET     $rel"
  $tmp = "$dst.download"
  Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $tmp
  if ((Get-FileHash $tmp -Algorithm SHA256).Hash -ne $want) { Remove-Item $tmp; throw "SHA-256 が一致しません: $rel" }
  Move-Item -Force $tmp $dst
}
"モデルの準備ができました: $root"
