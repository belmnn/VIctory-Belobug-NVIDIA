#!/usr/bin/env bash
# Linux counterpart of scripts/play.ps1: builds the Windows binary from Linux and
# runs it under Wine with vkd3d-proton (D3D12 on Vulkan). See docs/linux.md.
#
#   scripts/play-linux.sh setup                    Wine prefix + vkd3d-proton/DXVK from Proton, checks
#   scripts/play-linux.sh build [--release]        cross-compile with cargo-xwin
#   scripts/play-linux.sh check                    open D3D12 on the card and print what it reports
#   scripts/play-linux.sh visual [folder]          draw a 3D scene through the shader translator, save PNGs
#                                                  (default folder ~/victory-visual); no game needed
#   scripts/play-linux.sh run <exe> [options]      start the title (options below)
#   scripts/play-linux.sh victory <args...>        any victory.exe command (shaders, warm, config, ...)
#
# run options (same meaning as play.ps1):
#   --safe            without the newer, faster ways (try first when something is wrong)
#   --ray-tracing     the title's ray-traced indirect light
#   --fsr4k <preset>  quality | balanced | performance
#   --series-s        the Series S profile (1080p, less memory: recommended on 8 GB cards)
#   --release         target/.../release instead of target/.../diag
#   --set K=V         another setting, repeatable: --set VICTORY_PANEL=1
#   -- <args>         arguments for the title itself
#
# Environment you can set beforehand:
#   VICTORY_WINEPREFIX  the Wine prefix (default ~/.local/share/victory-wine)
#   VICTORY_PROTON      a Proton folder to take vkd3d-proton and DXVK from (default: newest Experimental/Hotfix/GE found)
#   WINE                the wine binary (default: wine on PATH)
#   VICTORY_GAME_DIR, VICTORY_CACHE_DIR, VICTORY_DATA_DIR, VICTORY_FIDELITYFX_DIR
#                       Linux paths; turned into Windows paths for the title (and kept, like play.ps1 keeps them)
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
target=x86_64-pc-windows-msvc
prefix=${VICTORY_WINEPREFIX:-$HOME/.local/share/victory-wine}
wine=${WINE:-wine}

die() { echo "play-linux: $*" >&2; exit 1; }
note() { echo "play-linux: $*" >&2; }

find_proton() {
    if [[ -n ${VICTORY_PROTON:-} ]]; then echo "$VICTORY_PROTON"; return; fi
    local steam dir
    for steam in "$HOME/.steam/steam" "$HOME/.local/share/Steam" "$HOME/.var/app/com.valvesoftware.Steam/data/Steam"; do
        for dir in "$steam/steamapps/common/Proton - Experimental" "$steam/steamapps/common/Proton Hotfix" \
                   $(ls -d "$steam"/compatibilitytools.d/GE-Proton* 2>/dev/null | sort -V -r); do
            [[ -d $dir/files/lib/wine/vkd3d-proton ]] && { echo "$dir"; return; }
        done
    done
    return 1
}

wine_env() {
    export WINEPREFIX=$prefix
    export WINEDEBUG=${WINEDEBUG:--all}
    # Ours (native) first: vkd3d-proton for D3D12, DXVK's dxgi beside it. winemenubuilder off: no desktop entries.
    export WINEDLLOVERRIDES="d3d12,d3d12core,dxgi,d3dcompiler_47=n,b;winemenubuilder.exe=d${WINEDLLOVERRIDES:+;$WINEDLLOVERRIDES}"
    # DXVK reports NVIDIA cards as AMD by default. This project takes AMD-only
    # paths when it sees AMD's vendor id (indirect.rs, emit/host.rs), so the
    # card has to be reported as what it is.
    export DXVK_CONFIG="dxgi.hideNvidiaGpu = False${DXVK_CONFIG:+; $DXVK_CONFIG}"
    # vkd3d-proton's own pipeline cache, kept outside the repository.
    export VKD3D_SHADER_CACHE_PATH=${VKD3D_SHADER_CACHE_PATH:-$prefix/vkd3d-cache}
    mkdir -p "$VKD3D_SHADER_CACHE_PATH"
    # NVIDIA's driver cache: large, so the pipelines the title makes stay between runs.
    export __GL_SHADER_DISK_CACHE_SIZE=${__GL_SHADER_DISK_CACHE_SIZE:-12000000000}
    export __GL_SHADER_DISK_CACHE_SKIP_CLEANUP=1
    # Paths the title sees must be Windows paths.
    local k
    for k in VICTORY_GAME_DIR VICTORY_CACHE_DIR VICTORY_DATA_DIR VICTORY_FIDELITYFX_DIR; do
        if [[ -n ${!k:-} && ${!k} == /* ]]; then
            export "$k=$(winpath "${!k}")"
        fi
    done
}

# Z:\ is the Linux root in every Wine prefix; no need to start wine for this.
winpath() { local p; p=$(realpath -m "$1"); echo "Z:${p//\//\\}"; }

exe_path() { echo "$root/target/$target/$1/victory.exe"; }

cmd_setup() {
    command -v "$wine" >/dev/null || die "no '$wine' on PATH (sudo pacman -S wine)"
    local proton; proton=$(find_proton) || die "no Proton with vkd3d-proton found; install Proton Experimental in Steam or set VICTORY_PROTON"
    note "Proton: $proton"
    wine_env
    if [[ ! -f $prefix/system.reg ]]; then
        note "creating the Wine prefix $prefix"
        "$wine" wineboot --init >/dev/null 2>&1 || true
        "$wine"server -w 2>/dev/null || wineserver -w || true
    fi
    local lib=$proton/files/lib/wine sys=$prefix/drive_c/windows/system32
    [[ -d $sys ]] || die "the prefix has no system32: $sys"
    cp -f "$lib"/vkd3d-proton/x86_64-windows/d3d12.dll "$lib"/vkd3d-proton/x86_64-windows/d3d12core.dll "$sys"/
    cp -f "$lib"/dxvk/x86_64-windows/dxgi.dll "$sys"/
    note "vkd3d-proton (d3d12, d3d12core) and DXVK (dxgi) copied into the prefix"

    # The runtime compiles its own helper passes (indirect clamp, ambient,
    # light probes) with D3DCompile; Wine's builtin d3dcompiler_47 fails on
    # them (E_FAIL), Microsoft's does not. Take one from VICTORY_D3DCOMPILER
    # or a game/tool already on this PC; else winetricks fetches it.
    local d3dc=${VICTORY_D3DCOMPILER:-} cand
    if [[ -z $d3dc ]]; then
        for cand in "$HOME"/Unity/Hub/Editor/*/Editor/Data/Tools/D3DCompiler_47.dll \
                    "$HOME"/.local/share/Steam/steamapps/common/*/d3dcompiler_47.dll \
                    "$HOME"/.local/share/Steam/steamapps/common/*/*/d3dcompiler_47.dll \
                    "$HOME"/.steam/steam/steamapps/common/*/d3dcompiler_47.dll; do
            [[ -f $cand ]] && file -b "$cand" | grep -q 'PE32+.*x86-64' && strings -el "$cand" | grep -q 'Microsoft Corporation' \
                && { d3dc=$cand; break; }
        done
    fi
    if [[ -n $d3dc ]]; then
        cp -f "$d3dc" "$sys/d3dcompiler_47.dll"
        note "Microsoft's d3dcompiler_47 copied in from $d3dc"
    elif command -v winetricks >/dev/null; then
        note "no Microsoft d3dcompiler_47 found here; winetricks downloads it from Microsoft"
        winetricks -q d3dcompiler_47 || note "WARNING: winetricks failed; the runtime's helper passes will not build"
    else
        note "WARNING: no Microsoft d3dcompiler_47.dll: set VICTORY_D3DCOMPILER to one, or install winetricks"
    fi

    command -v vulkaninfo >/dev/null && vulkaninfo --summary 2>/dev/null | grep -m1 deviceName | sed 's/^ */play-linux: Vulkan: /' >&2 || true
    grep -qm1 avx2 /proc/cpuinfo || note "WARNING: this CPU has no AVX2; the title needs it"
    local ram; ram=$(awk '/MemTotal/ {print int($2/1048576)}' /proc/meminfo)
    local swap; swap=$(awk '/SwapTotal/ {print int($2/1048576)}' /proc/meminfo)
    note "RAM ${ram} GB, swap ${swap} GB (the README measures ~30 GB private memory; 64 GB recommended)"
    (( ram + swap >= 60 )) || note "WARNING: RAM + swap under 60 GB; expect the title to run out of memory"
    command -v cargo-xwin >/dev/null || [[ -x $HOME/.cargo/bin/cargo-xwin ]] || note "next: cargo install --locked cargo-xwin"
    note "done. next: scripts/play-linux.sh build"
}

cmd_build() {
    local profile=diag features=(--features diagnostics)
    [[ ${1:-} == --release ]] && { profile=release; features=(); }
    local xwin; xwin=$(command -v cargo-xwin || echo "$HOME/.cargo/bin/cargo-xwin")
    [[ -x $xwin ]] || die "cargo-xwin missing: cargo install --locked cargo-xwin"
    cd "$root"
    "$xwin" build --locked --profile "$profile" -p victory "${features[@]}" --target "$target"
    note "built $(exe_path "$profile")"
}

run_victory() {
    local build=$1; shift
    local victory; victory=$(exe_path "$build")
    [[ -f $victory ]] || die "no $victory. Build it first: scripts/play-linux.sh build${build/diag/}"
    [[ -f $prefix/drive_c/windows/system32/d3d12core.dll ]] || die "the prefix is not set up: scripts/play-linux.sh setup"
    wine_env
    cd "$root"   # victory.toml is looked for here
    # Mesa's EGL complains about the NVIDIA card on every start; it is harmless.
    "$wine" "$victory" "$@" 2> >(grep -v --line-buffered -e '^MESA-EGL' -e '^pci id for fd' >&2)
}

cmd_check() {
    # warm on an empty book opens the device and reports the adapter, then has nothing to make.
    VICTORY_LOG=${VICTORY_LOG:-info} run_victory diag warm --limit 0 2>&1 \
        | grep -E 'host D3D12 (adapter|device)|wave lanes|view heaps|Hiding actual GPU|vendor ID|error|Error' || true
    note "('Path not found' at the end is warm finding no pipeline book yet: expected before the first run)"
    note "vendor should be 0x10de (NVIDIA); 0x1002 means DXVK is still hiding the card"
}

cmd_visual() {
    local out=${1:-$HOME/victory-visual}
    [[ -f $prefix/drive_c/windows/system32/d3dcompiler_47.dll ]] || die "the prefix is not set up: scripts/play-linux.sh setup"
    mkdir -p "$out"
    local xwin; xwin=$(command -v cargo-xwin || echo "$HOME/.cargo/bin/cargo-xwin")
    cd "$root"
    # The tests in crates/victory-shader/src/emit/visual_tests.rs, built for Windows.
    local exe
    exe=$("$xwin" test --locked --no-run -p victory-shader --target "$target" --message-format=json 2>/dev/null \
        | grep -o '"executable":"[^"]*victory_shader-[^"]*"' | tail -1 | cut -d'"' -f4) || true
    [[ -n $exe && -f $exe ]] || die "the shader tests did not build: cargo xwin test -p victory-shader --target $target"
    wine_env
    VICTORY_VISUAL_OUT=$(winpath "$out") "$wine" "$exe" visual_tests --nocapture --test-threads=1 2>&1 \
        | grep -E 'frame|got|test result|panicked|differs|FAILED' | sed 's/^/play-linux: /' >&2
    note "frames in $out"
}

cmd_run() {
    local exe="" safe=0 rt=0 fsr="" console=series-x build=diag extra=() title=()
    while (($#)); do
        case $1 in
            --safe) safe=1 ;;
            --ray-tracing) rt=1 ;;
            --fsr4k) fsr=${2:?--fsr4k needs quality, balanced or performance}; shift
                     [[ $fsr =~ ^(quality|balanced|performance)$ ]] || die "--fsr4k: quality, balanced or performance" ;;
            --series-s) console=series-s ;;
            --release) build=release ;;
            --set) [[ ${2:-} == *=* ]] || die "--set needs K=V"; extra+=("$2"); shift ;;
            --) shift; title=("$@"); break ;;
            -*) die "unknown option $1" ;;
            *) [[ -z $exe ]] || die "one executable only"; exe=$1 ;;
        esac
        shift
    done
    [[ -n $exe ]] || die "usage: scripts/play-linux.sh run <path of your copy's executable> [options]"
    [[ -f $exe ]] || die "no $exe"

    # Settings left over in this shell go, as in play.ps1; where your files are stays.
    local k discarded=()
    for k in $(compgen -e | grep '^VICTORY_' || true); do
        case $k in VICTORY_CONFIG|VICTORY_GAME_DIR|VICTORY_CACHE_DIR|VICTORY_DATA_DIR|VICTORY_FIDELITYFX_DIR|VICTORY_WINEPREFIX|VICTORY_PROTON) ;;
            *) discarded+=("$k"); unset "$k" ;;
        esac
    done
    ((${#discarded[@]})) && note "discarded inherited ${discarded[*]}; use --set to pass them"

    local settings=(
        VICTORY_TEXTURE_NO_WAIT=1 VICTORY_RELAY=2 VICTORY_WIDE_BACK=1 VICTORY_CARD_REHASH_RUNS=1
        VICTORY_JOIN_COPIES=1 VICTORY_INDIRECT_WINDOW=1 VICTORY_RELAY_COPY=1 VICTORY_CARD_STEPS=2
        VICTORY_INDIRECT_BATCH=2 VICTORY_MAP_THREADS=1 VICTORY_TITLE_PRIORITIES=0 VICTORY_CARD_AWAKE=1
        VICTORY_SHOW_AFTER=1 VICTORY_AMBIENT=0.8
    )
    [[ $build == diag ]] && settings+=(VICTORY_D3D12_DRED=light)
    if ((safe)); then settings+=(VICTORY_UNDER_WIDE=0 VICTORY_LAND_ECHO=0)
    else settings+=(VICTORY_THIN=1 VICTORY_JOIN_PARTS=8 VICTORY_UPLOAD_AHEAD=1); fi
    ((rt)) && settings+=(VICTORY_BVH_BUILDER=1)
    [[ -n $fsr ]] && settings+=(VICTORY_FSR_4K=$fsr)
    settings+=("${extra[@]}")
    for k in "${settings[@]}"; do export "$k"; done

    note "$(winpath "$exe") on $console, $build build"
    run_victory "$build" run "$(winpath "$exe")" --execute --console "$console" ${title:+-- "${title[@]}"}
}

case ${1:-} in
    setup) shift; cmd_setup "$@" ;;
    build) shift; cmd_build "$@" ;;
    check) shift; cmd_check ;;
    visual) shift; cmd_visual "$@" ;;
    run) shift; cmd_run "$@" ;;
    victory) shift
        # Linux paths that exist (shader archives, the game folder) become Windows paths.
        args=(); for a in "$@"; do if [[ $a == /* && -e $a ]]; then args+=("$(winpath "$a")"); else args+=("$a"); fi; done
        run_victory diag "${args[@]}" ;;
    *) sed -n '2,26p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 1 ;;
esac
