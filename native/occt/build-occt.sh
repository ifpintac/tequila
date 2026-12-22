#!/usr/bin/env bash
# Build tequila-occt on a Mac against Homebrew's OpenCASCADE, or on Linux
# against one build-occt-library.sh built, and gather it with the libraries
# it loads into native/occt/build/occt - the folder scripts/package-macos.sh
# puts in Tequila.app/Contents/MacOS/occt, and scripts/package-linux.sh
# beside the programs.
#
# The counterpart of build-occt.bat. Windows builds against OCCT 8.0.1's
# release; Homebrew had 7.9 in October 2026, which has everything the helper
# uses (DESTEP_Parameters arrived in 7.8). Without the helper, Tequila reads
# STEP with truck, its own reader, which gets some CAD packages' files wrong.
#
# Written on Windows and not yet run on a Mac: expect to adjust it once.
#
# Usage:  bash native/occt/build-occt.sh
# Needs:  a Mac: Xcode Command Line Tools; brew install opencascade
#         dylibbundler (or OCCT_DIR pointing at an OpenCASCADE install).
#         Linux: GCC and patchelf, and OCCT_DIR pointing at what
#         build-occt-library.sh installed (its default when unset).
# Result: native/occt/build/occt/tequila-occt, its libraries in libs/, and
#         their licences in licenses/.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
out="$here/build/occt"
# The same libraries build-occt.bat links.
libs=(TKernel TKMath TKG2d TKG3d TKGeomBase TKBRep TKTopAlgo TKMesh TKShHealing TKXSBase TKDE TKDESTEP TKDEIGES TKXCAF TKLCAF TKCAF TKCDF TKRWMesh TKService TKV3d TKVCAF)

# The one check that matters: it reads STEP files, and healing and meshing
# side by side gives what OpenCASCADE does alone, to the byte.
check() {
    local data="$here/../../crates/tequila-import/tests/data"
    local answers name
    answers="$(mktemp -d -t tequila-occt.XXXXXX)"
    for name in two_bodies healing assembly layers; do
        if ! "$out/tequila-occt" "$data/$name.step" "$answers/ours" 0.002 0.5 >/dev/null || [ ! -s "$answers/ours" ]; then
            echo "Built, but it did not read $data/$name.step" >&2
            exit 1
        fi
        if ! TEQUILA_OCCT_PLAIN=1 "$out/tequila-occt" "$data/$name.step" "$answers/plain" 0.002 0.5 >/dev/null || ! cmp "$answers/ours" "$answers/plain"; then
            echo "Built, but it does not read $data/$name.step as OpenCASCADE alone does" >&2
            exit 1
        fi
    done
    rm -rf "$answers"
    echo "Built and checked: $out/tequila-occt"
}

if [ "$(uname -s)" = "Linux" ]; then
    occt="${OCCT_DIR:-$here/build/opencascade/install}"
    if [ ! -f "$occt/include/opencascade/Standard.hxx" ]; then
        echo "OpenCASCADE not found at $occt: run bash native/occt/build-occt-library.sh, or set OCCT_DIR" >&2
        exit 1
    fi
    command -v patchelf >/dev/null || { echo "patchelf not found: apt install patchelf" >&2; exit 1; }
    rm -rf "$out"
    mkdir -p "$out/libs" "$out/licenses/opencascade"
    occt_lib="$occt/lib"
    [ -d "$occt_lib" ] || occt_lib="$occt/lib64"
    link=()
    for name in "${libs[@]}"; do link+=("-l$name"); done
    # Its libraries in libs/ beside it, found there wherever it is unpacked.
    # The linker looks for what each library itself needs (TKGeomAlgo,
    # TKHLR, TKBO) by -rpath-link, not -L.
    g++ -std=c++17 -O2 -DNDEBUG -pthread \
        -I"$occt/include/opencascade" "$here/tequila_occt.cpp" \
        -L"$occt_lib" "${link[@]}" \
        -Wl,-rpath-link,"$occt_lib" \
        -Wl,-rpath,'$ORIGIN/libs' \
        -o "$out/tequila-occt"
    # Every OpenCASCADE library it loads, with the links its name goes by,
    # each finding the others beside itself. The system's own (libc, FreeType,
    # X11) are the system's.
    LD_LIBRARY_PATH="$occt_lib" ldd "$out/tequila-occt" | awk '/=>/ { print $3 }' | grep -F "$occt_lib/" | while read -r library; do
        base="$(basename "$library")"
        cp -L "$library" "$out/libs/$base"
        patchelf --set-rpath '$ORIGIN' "$out/libs/$base"
    done
    for file in "$occt"/share/doc/opencascade*/*LGPL* "$occt"/share/doc/opencascade*/*EXCEPTION* "$occt"/share/opencascade/*LGPL* "$occt"/share/opencascade/*EXCEPTION* "$occt"/*LGPL* "$occt"/*EXCEPTION* "$here"/build/opencascade/OCCT-*/LICENSE_LGPL_21.txt "$here"/build/opencascade/OCCT-*/OCCT_LGPL_EXCEPTION.txt; do
        [ -f "$file" ] && cp "$file" "$out/licenses/opencascade/"
    done
    check
    exit 0
fi
if [ "$(uname -s)" != "Darwin" ]; then
    echo "This builds for macOS and Linux; on Windows use build-occt.bat." >&2
    exit 1
fi
occt="${OCCT_DIR:-$(brew --prefix opencascade 2>/dev/null || true)}"
if [ ! -d "$occt/include/opencascade" ]; then
    echo "OpenCASCADE not found: brew install opencascade, or set OCCT_DIR" >&2
    exit 1
fi
command -v dylibbundler >/dev/null || { echo "dylibbundler not found: brew install dylibbundler" >&2; exit 1; }

rm -rf "$out"
mkdir -p "$out/libs" "$out/licenses"

link=()
for name in "${libs[@]}"; do link+=("-l$name"); done
# Room in its header for the longer names dylibbundler gives its libraries:
# an OpenCASCADE that build-occt-library.sh built names them @rpath/...,
# shorter than what replaces them.
clang++ -std=c++17 -O2 -DNDEBUG \
    -I"$occt/include/opencascade" "$here/tequila_occt.cpp" \
    -L"$occt/lib" "${link[@]}" \
    -Wl,-headerpad_max_install_names \
    -o "$out/tequila-occt"

# Every library it loads that is not the system's, copied into libs/ and
# pointed at from there; dylibbundler signs what it changes (ad hoc).
dylibbundler -od -b -cd -x "$out/tequila-occt" -d "$out/libs/" -p @executable_path/libs/ \
    -s "$occt/lib" -s "$(brew --prefix)/lib"

# dylibbundler can leave a library with the same rpath twice, which macOS
# 15's loader refuses outright ("duplicate LC_RPATH"): one of each is kept,
# and what changed is signed again.
for file in "$out/tequila-occt" "$out"/libs/*.dylib; do
    rpaths="$(otool -l "$file" | awk '/cmd LC_RPATH/ { getline; getline; print $2 }')"
    changed=0
    for rpath in $(printf '%s\n' "$rpaths" | sort | uniq -d); do
        count="$(printf '%s\n' "$rpaths" | grep -cxF "$rpath")"
        for _ in $(seq 2 "$count"); do
            install_name_tool -delete_rpath "$rpath" "$file"
            changed=1
        done
    done
    if [ "$changed" = 1 ]; then codesign --force -s - "$file"; fi
done

# Their licence texts: OpenCASCADE's (LGPL 2.1 with its exception) and each
# library's that came with it, by the Homebrew package it is from.
licences() { # <folder> <name>: the licence files at the top of the folder
    local found=()
    while IFS= read -r file; do found+=("$file"); done < <(find "$1/" -maxdepth 1 -type f \( -iname 'LICENSE*' -o -iname 'LICENCE*' -o -iname 'COPYING*' -o -iname '*LGPL*' -o -iname '*EXCEPTION*' -o -iname 'NOTICE*' \))
    if [ "${#found[@]}" -gt 0 ]; then
        mkdir -p "$out/licenses/$2"
        cp "${found[@]}" "$out/licenses/$2/"
    fi
}
if [ "$occt" -ef "$(brew --prefix opencascade 2>/dev/null || true)" ]; then
    for formula in opencascade $(brew deps --installed opencascade 2>/dev/null); do
        prefix="$(brew --prefix "$formula" 2>/dev/null || true)"
        [ -d "$prefix" ] && licences "$prefix" "$formula"
    done
else
    # One build-occt-library.sh built (the Intel Mac's): OpenCASCADE's
    # licence where it installs it, and the Homebrew packages of the
    # libraries copied beside it (FreeType and what FreeType loads).
    for folder in "$occt" "$occt"/share/doc/opencascade*; do
        [ -d "$folder" ] && licences "$folder" opencascade
    done
    for library in "$out"/libs/*.dylib; do
        for original in "$(brew --prefix)"/opt/*/lib/"$(basename "$library")"; do
            [ -e "$original" ] || continue
            # The package's own folder in the Cellar, whichever of its
            # names (freetype, freetype2) found it.
            prefix="$(cd "$(dirname "$original")/.." && pwd -P)"
            licences "$prefix" "$(basename "$(dirname "$prefix")")"
        done
    done
fi

check
