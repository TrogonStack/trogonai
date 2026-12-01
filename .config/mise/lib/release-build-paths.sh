# shellcheck shell=bash

configure_release_build_paths() {
    local checkout="$1" sysroot
    sysroot="$(rustc --print sysroot)"
    local roots=("$checkout" "${CARGO_HOME:-$HOME/.cargo}" "${RUSTUP_HOME:-$HOME/.rustup}" "$sysroot")
    local replacements=(/workspace /cargo /rustup /rust-toolchain)
    local encoded="${CARGO_ENCODED_RUSTFLAGS-}" flag
    if [[ -z "${CARGO_ENCODED_RUSTFLAGS+x}" ]]; then
        local inherited=()
        IFS=$' \t\n\r\v\f' read -r -d '' -a inherited < <(printf '%s\0' "${RUSTFLAGS:-}")
        for flag in "${inherited[@]-}"; do
            if [[ -n "$flag" ]]; then
                encoded+="${encoded:+$'\x1f'}$flag"
            fi
        done
    fi

    RELEASE_NATIVE_FLAGS_FILE="$(mktemp /tmp/release-native-flags.XXXXXXXX)"
    trap 'rm -f "$RELEASE_NATIVE_FLAGS_FILE"' EXIT
    chmod 600 "$RELEASE_NATIVE_FLAGS_FILE"
    local i prefix physical mapping option
    for i in "${!roots[@]}"; do
        local aliases=("${roots[i]}")
        if [[ -d "${roots[i]}" ]]; then
            physical="$(cd "${roots[i]}" && pwd -P)"
            if [[ "$physical" != "${roots[i]}" ]]; then
                aliases+=("$physical")
            fi
        fi
        for prefix in "${aliases[@]}"; do
            mapping="$prefix=${replacements[i]}"
            encoded+="${encoded:+$'\x1f'}--remap-path-prefix=$mapping"
            for option in -ffile-prefix-map -fdebug-prefix-map; do
                flag="$option=$mapping"
                flag="${flag//\\/\\\\}"
                flag="${flag//\"/\\\"}"
                printf '"%s"\n' "$flag" >> "$RELEASE_NATIVE_FLAGS_FILE"
            done
        done
    done

    # cc defaults to whitespace splitting; response files preserve the caller's flag parsing mode.
    export CARGO_ENCODED_RUSTFLAGS="$encoded"
    export CFLAGS="${CFLAGS:+$CFLAGS }@$RELEASE_NATIVE_FLAGS_FILE"
    export CXXFLAGS="${CXXFLAGS:+$CXXFLAGS }@$RELEASE_NATIVE_FLAGS_FILE"
}
