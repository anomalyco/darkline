#!/bin/sh
# Download the PP-OCR models reader-ocr uses into a models directory
# (default: $READER_OCR_MODELS or ~/.cache/reader-ocr/models) and check them.
#
#   crates/ocr/scripts/fetch-models.sh            # default set, FP32 (about 52 MB)
#   crates/ocr/scripts/fetch-models.sh --fp16     # FP16 wire variants (about 26 MB)
#
# All the models are Apache-2.0 PaddlePaddle official ONNX exports, with deterministic FP16
# wire variants of the same weights for --fp16, served from Anomaly's release service. The
# .yml configuration is shared by both modes; only the .onnx weights differ.
set -e
DIR="${READER_OCR_MODELS:-$HOME/.cache/reader-ocr/models}"
BASE=https://anoma.ly/release/darkline/files
FP16=0
mkdir -p "$DIR"

for arg in "$@"; do
  case "$arg" in
    --fp16) FP16=1 ;;
    *) echo "usage: crates/ocr/scripts/fetch-models.sh [--fp16]" >&2; exit 2 ;;
  esac
done

sha256() { # file
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | cut -d' ' -f1
  else
    shasum -a 256 "$1" | cut -d' ' -f1
  fi
}

download() { # model file sha256 published_name
  mkdir -p "$DIR/$1"
  out="$DIR/$1/$2"
  if [ -s "$out" ] && [ "$(sha256 "$out")" = "$3" ]; then
    return 0
  fi
  if ! curl -sfL -o "$out.part" "$BASE/$3/$4"; then
    rm -f "$out.part"
    echo "couldn't fetch $1/$2 from $BASE/$3/$4" >&2
    exit 1
  fi
  got=$(sha256 "$out.part")
  [ "$got" = "$3" ] || { rm -f "$out.part"; echo "checksum mismatch for $1/$2" >&2; exit 1; }
  mv "$out.part" "$out"
}

# The FP32 files and every .yml configuration (both modes share the configurations). With
# --fp16 the .onnx weights come from fetch_fp16 instead.
fetch() { # model file sha256 published_name
  if [ "$FP16" = 1 ] && [ "${2##*.}" = onnx ]; then
    return 0
  fi
  download "$@"
}

# The FP16 wire variants of the same weights, only with --fp16.
fetch_fp16() { # model file sha256 published_name
  [ "$FP16" = 1 ] || return 0
  download "$@"
}

# Detection and recognition (Latin, Chinese, Japanese), the tiny pair, Arabic, and page
# orientation.
fetch PP-OCRv6_small_det inference.onnx d73e0058b7a8086bbd57f3d10b8bcd4ff95363f67e06e2762b5e814fe9c9410e PP-OCRv6_small_det.onnx
fetch PP-OCRv6_small_det inference.yml 193f435274bf9f0b5f71a929bbfbcf148282df7e633b34e7c373e8f44741b516 PP-OCRv6_small_det.yml
fetch PP-OCRv6_small_rec inference.onnx 5435fd747c9e0efe15a96d0b378d5bd157e9492ed8fd80edf08f30d02fa24634 PP-OCRv6_small_rec.onnx
fetch PP-OCRv6_small_rec inference.yml ab078671bb49f06228eadccd34f1bb501e157f7a047095ffb943ba81512c77d1 PP-OCRv6_small_rec.yml
fetch PP-OCRv6_tiny_det inference.onnx 193bab7a04fca699a6c82e6abb5b81bdb28177f0abd4062552b04908dafb19f8 PP-OCRv6_tiny_det.onnx
fetch PP-OCRv6_tiny_det inference.yml 3ac018be6f97499a08faa3bbdeb33640968d9307f6736d152902747a9f259593 PP-OCRv6_tiny_det.yml
fetch PP-OCRv6_tiny_rec inference.onnx 9ef676d6ed3c88256a2d92c640c44f25b0c40947e111b14b8be8f594091563e6 PP-OCRv6_tiny_rec.onnx
fetch PP-OCRv6_tiny_rec inference.yml 66170210bad538e83fff3c4a3867e547d6bf20b50d64b20347c4b913f3034ea1 PP-OCRv6_tiny_rec.yml
fetch arabic_PP-OCRv5_mobile_rec inference.onnx 799113ebf267fbe742deb99eb36e8d42c9ddc5291ceacf92add41b4d52a59110 arabic_PP-OCRv5_mobile_rec.onnx
fetch arabic_PP-OCRv5_mobile_rec inference.yml 21368419e6c016c31db55d316d59e11c128e1913e6e6fe10287084710043d3a6 arabic_PP-OCRv5_mobile_rec.yml
fetch PP-LCNet_x1_0_doc_ori inference.onnx af9a0a4f317ff0709ce752067807f819cb15d883f8ecad89f28df1c6ee2d9c92 PP-LCNet_x1_0_doc_ori.onnx
fetch PP-LCNet_x1_0_doc_ori inference.yml 9e195eb729a8173588cd0e8a852c8b373aa606e79e77b4ac7d8346f5426caf26 PP-LCNet_x1_0_doc_ori.yml

# The same weights as FP16 wire variants (--fp16); the .yml files above are shared.
fetch_fp16 PP-OCRv6_small_det inference.onnx b53dc00c618e9c77d2602b815527d9c4ac74a4916b54971e4da9643bbc8364cc PP-OCRv6_small_det-fp16.onnx
fetch_fp16 PP-OCRv6_small_rec inference.onnx 3d994c22285b8dba95d3e92add80191640054e92c316bb04b6b303a562947743 PP-OCRv6_small_rec-fp16.onnx
fetch_fp16 PP-OCRv6_tiny_det inference.onnx ff8cc3111288b0b1c2c364a5c9c0f4187278a701c9874718ce6eccbc00e76a8f PP-OCRv6_tiny_det-fp16.onnx
fetch_fp16 PP-OCRv6_tiny_rec inference.onnx 4831ab3e84fc176b8a0839da81076a550301a7468f3c3eb3e9b3cdb8e8721cad PP-OCRv6_tiny_rec-fp16.onnx
fetch_fp16 arabic_PP-OCRv5_mobile_rec inference.onnx c02343e2bc220ef58e608eeec727479577c000734e56acbbe32c4a918c5ac4af arabic_PP-OCRv5_mobile_rec-fp16.onnx
fetch_fp16 PP-LCNet_x1_0_doc_ori inference.onnx 552057248332dde371c3685526fa3e3376e1a6bf5d69e2a340960222f114b659 PP-LCNet_x1_0_doc_ori-fp16.onnx

echo "models in $DIR"
