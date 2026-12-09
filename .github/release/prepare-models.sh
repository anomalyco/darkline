#!/usr/bin/env bash
# prepare-models.sh <artifact> <out-dir>: builds the exact files the release
# publishes for a model artifact, from models/<kind>/manifest.tsv.
#
#   prepare-models.sh ocr-models "$RUNNER_TEMP/out"
#
# Runs in the unprivileged prepare job. Upstream files come from
# MODELS_CACHE_DIR when it holds one with the pinned SHA-256, and from
# their manifest URL otherwise: a release asset of anomalyco/darkline, a
# private repository, so it is fetched with gh (GH_TOKEN in CI). A Python with
# onnx and onnxconverter-common is needed only when the manifest has fp16 rows
# (PYTHON selects it; the default is python3). Every file, whatever its kind, is checked against its
# pinned SHA-256 before it is written to <out-dir>; an fp16 file is converted
# twice and the two runs must be bit-identical (the conversion is
# deterministic, and that is why its digest can be pinned).
. "$(dirname "$0")/lib.sh"

[ $# -eq 2 ] || die "Usage: $0 <artifact> <out-dir>"
artifact=$1
out=$(posix "$2")
case "$artifact" in
  ocr-models) subdir=models/ocr ;;
  scan-models) subdir=models/scan ;;
  *) die "Unknown artifact '$artifact' (expected ocr-models or scan-models)." ;;
esac
root=$(cd "$(dirname "$0")/../.." && pwd)
manifest=$root/$subdir/manifest.tsv
[ -f "$manifest" ] || die "Missing $manifest."

PYTHON=${PYTHON:-python3}
temporary=$(mktemp -d)
trap 'rm -rf "$temporary"' EXIT HUP INT TERM

hash_of() { sha256 "$1" | cut -c1-64; }

check_hash() { # file expected what
  local got
  got=$(hash_of "$1")
  [ "$got" = "$2" ] || die "$3: SHA-256 mismatch (expected $2, got $got)."
}

# find_cached <url> <filename> <sha256>: prints a cache file with exactly that
# SHA-256, in either of the layouts the OCR code already uses under
# MODELS_CACHE_DIR (<filename>, or <model>/inference.<ext>), or nothing.
find_cached() {
  local filename=$2 want=$3 model ext dir
  [ -n "${MODELS_CACHE_DIR:-}" ] || return 0
  ext=${filename##*.}
  model=${filename%.*}
  local candidates=("$MODELS_CACHE_DIR/$model/inference.$ext" "$MODELS_CACHE_DIR/${model}_onnx/inference.$ext" "$MODELS_CACHE_DIR/$filename")
  for dir in "${candidates[@]}"; do
    [ -f "$dir" ] || continue
    if [ "$(hash_of "$dir")" = "$want" ]; then
      printf '%s\n' "$dir"
      return 0
    fi
  done
}

# fetch_one <url> <filename> <sha256> <dest>: copies from the cache or downloads
# the upstream file to <dest>, then verifies its SHA-256.
fetch_one() {
  local url=$1 filename=$2 want=$3 dest=$4 src part
  part=$temporary/fetch.$$
  src=$(find_cached "$url" "$filename" "$want")
  if [ -n "$src" ]; then
    printf '  from the cache: %s\n' "$src"
    cp -- "$src" "$part"
  else
    printf '  download: %s\n' "$url"
    local rest=${url#https://github.com/anomalyco/darkline/releases/download/}
    gh release download "${rest%%/*}" --repo anomalyco/darkline --pattern "${rest#*/}" --output "$part" ||
      die "Download failed: $url"
  fi
  check_hash "$part" "$want" "$filename"
  mv -- "$part" "$dest"
}

# convert <src> <dst>: the pinned FP16 conversion, with no warnings on stderr.
convert() {
  "$PYTHON" - "$1" "$2" <<'PY'
import sys
import warnings

warnings.filterwarnings("ignore")

import onnx
from onnxconverter_common import float16

model = onnx.load(sys.argv[1])
onnx.save(float16.convert_float_to_float16(model, keep_io_types=True, disable_shape_infer=True), sys.argv[2])
PY
}

# ---- the manifest ---------------------------------------------------------

# Upstream files come only from releases of this repository, never a third party.
https_re='^https://github\.com/anomalyco/darkline/releases/download/[A-Za-z0-9._-]+/[A-Za-z0-9._+-]+$'
targets=() filenames=() kinds=() shas=() sources=() source_shas=()
declare -A seen_target=() seen_filename=()
while IFS=$'\t' read -r target filename kind sha256 source source_sha256 || [ -n "${target:-}" ]; do
  case "$target" in '' | '#'*) continue ;; esac
  [ -n "$source_sha256" ] || die "$subdir/manifest.tsv: $target: expected 6 tab-separated columns."
  [[ "$target" =~ ^[a-z0-9]+(-[a-z0-9_]+){0,3}$ ]] || die "$subdir/manifest.tsv: invalid target '$target'."
  [[ "$filename" =~ ^[A-Za-z0-9][A-Za-z0-9._+-]{0,199}$ ]] && [[ "$filename" != *".."* ]] ||
    die "$subdir/manifest.tsv: $target: invalid filename '$filename'."
  [[ "$sha256" =~ ^[0-9a-f]{64}$ ]] || die "$subdir/manifest.tsv: $target: invalid sha256 '$sha256'."
  [[ "$source_sha256" =~ ^[0-9a-f]{64}$ ]] ||
    die "$subdir/manifest.tsv: $target: invalid source_sha256 '$source_sha256'."
  case "$kind" in
    upstream | repo)
      [ "$source_sha256" = "$sha256" ] || die "$subdir/manifest.tsv: $target: a $kind source's sha256 is its source_sha256."
      ;;
    fp16) ;;
    *) die "$subdir/manifest.tsv: $target: unknown kind '$kind'." ;;
  esac
  case "$kind" in
    upstream)
      [[ "$source" =~ $https_re ]] && [[ "$source" != *".."* ]] ||
        die "$subdir/manifest.tsv: $target: source is not a release asset of anomalyco/darkline: $source"
      ;;
    fp16)
      [[ "$source" =~ ^[A-Za-z0-9][A-Za-z0-9._+-]{0,199}$ ]] && [[ "$source" != *".."* ]] ||
        die "$subdir/manifest.tsv: $target: source is not an upstream filename: $source"
      ;;
  esac
  [ -z "${seen_target[$target]:-}" ] || die "$subdir/manifest.tsv: duplicate target '$target'."
  [ -z "${seen_filename[$filename]:-}" ] || die "$subdir/manifest.tsv: duplicate filename '$filename'."
  seen_target[$target]=1
  seen_filename[$filename]=1
  targets+=("$target")
  filenames+=("$filename")
  kinds+=("$kind")
  shas+=("$sha256")
  sources+=("$source")
  source_shas+=("$source_sha256")
done < "$manifest"
[ "${#targets[@]}" -gt 0 ] || die "$subdir/manifest.tsv has no entries (every line is a comment or blank); nothing to prepare."

# ---- the output directory -------------------------------------------------

if [ -e "$out" ]; then
  [ -d "$out" ] || die "$out is not a directory."
  [ -z "$(find "$out" -mindepth 1 -maxdepth 1 -print -quit)" ] || die "$out is not empty; remove its files first."
else
  mkdir -p "$out"
fi

# ---- one file per manifest row -------------------------------------------

for i in "${!targets[@]}"; do
  target=${targets[$i]}
  filename=${filenames[$i]}
  kind=${kinds[$i]}
  sha256=${shas[$i]}
  source=${sources[$i]}
  source_sha256=${source_shas[$i]}
  dest=$out/$filename
  printf '%s -> %s (%s)\n' "$target" "$filename" "$kind"
  case "$kind" in
    upstream)
      fetch_one "$source" "$filename" "$sha256" "$dest"
      ;;
    repo)
      case "$source" in
        /*) die "$subdir/manifest.tsv: $target: repo source '$source' is absolute." ;;
        *..*) die "$subdir/manifest.tsv: $target: repo source '$source' contains '..'." ;;
      esac
      [ -f "$root/$source" ] || die "$subdir/manifest.tsv: $target: repo source '$source' is not a file."
      cp -- "$root/$source" "$temporary/repo"
      check_hash "$temporary/repo" "$sha256" "$filename"
      mv -- "$temporary/repo" "$dest"
      ;;
    fp16)
      url=""
      for j in "${!filenames[@]}"; do
        if [ "${kinds[$j]}" = upstream ] && [ "${filenames[$j]}" = "$source" ]; then url=${sources[$j]}; fi
      done
      [ -n "$url" ] || die "$subdir/manifest.tsv: $target: no upstream entry publishes '$source'."
      src=""
      if [ -f "$out/$source" ]; then
        src=$out/$source
      else
        src=$(find_cached "$url" "$source" "$source_sha256")
      fi
      if [ -z "$src" ]; then
        src=$temporary/upstream
        fetch_one "$url" "$source" "$source_sha256" "$src"
      fi
      check_hash "$src" "$source_sha256" "$source (upstream of $filename)"
      command -v "$PYTHON" > /dev/null || die "PYTHON=$PYTHON not found (needed for fp16 entries)."
      "$PYTHON" -c 'import onnx, onnxconverter_common' 2> /dev/null ||
        die "PYTHON=$PYTHON lacks onnx and onnxconverter-common (pip install onnx onnxconverter-common)."
      first=$temporary/fp16-first.onnx
      second=$temporary/fp16-second.onnx
      convert "$src" "$first"
      convert "$src" "$second"
      cmp -s -- "$first" "$second" ||
        die "$filename: two conversions of $source are not bit-identical (a nondeterministic conversion cannot be pinned)."
      check_hash "$first" "$sha256" "$filename"
      mv -- "$first" "$dest"
      ;;
  esac
  [ -f "$dest" ] && [ ! -L "$dest" ] || die "$filename was not written to $out."
  printf '  %s bytes, sha256 %s\n' "$(wc -c < "$dest" | tr -d ' ')" "$(hash_of "$dest")"
done

printf 'prepared %s: %s files in %s\n' "$artifact" "${#targets[@]}" "$out"
