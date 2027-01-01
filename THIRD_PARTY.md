# 利用しているモデルとライブラリ

## 音声モデル(配布ZIPに同梱)

| 用途 | モデル | 提供元 | ライセンス |
|---|---|---|---|
| 確定文の認識 | [Haas-ja-v1.0](https://huggingface.co/third-intelligence/Haas-ja-v1.0)([ONNX変換版](https://huggingface.co/csukuangfj/sherpa-onnx-nemo-haas-ja-v1.0-int8)) | Third Intelligence、sherpa-onnx | Apache-2.0 |
| 仮の文の認識 | [reazonspeech-k2-v2](https://huggingface.co/reazon-research/reazonspeech-k2-v2) | Reazon Human Interaction Lab | Apache-2.0 |
| 話者の特徴 | [3D-Speaker CAM++](https://github.com/modelscope/3D-Speaker) | Alibaba(3D-Speaker) | Apache-2.0 |
| 音声の検出 | [Silero VAD](https://github.com/snakers4/silero-vad) | Silero Team | MIT |

## 主なライブラリ

sherpa-onnx(Apache-2.0)、ONNX Runtime(MIT)、egui / eframe(MIT または Apache-2.0)、wasapi(MIT)、Anthropic Rust SDK(Apache-2.0)。

配布ZIPの `licenses` フォルダに、組み込んだRustライブラリの一覧とライセンス全文を入れています。

## 計測に使ったデータ(同梱しない)

[FLEURS](https://huggingface.co/datasets/google/fleurs)(CC BY 4.0)、[Common Voice 17.0](https://commonvoice.mozilla.org/)(CC0)。
