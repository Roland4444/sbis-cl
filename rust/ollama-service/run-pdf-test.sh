#!/usr/bin/env bash
# Real PDF regressions, without AMQP or Lisp. The production .env is not edited.
set -u
origin="$PWD"
cd -- "$(dirname -- "${BASH_SOURCE[0]}")" || exit 1
log="$PWD/pdf-test-results.txt"
start=$SECONDS
export CARGO_TERM_COLOR=never
# Direct probe variables are test-only. Never leak a previous path into another run.
unset DIRECT_PDF_REQUEST DIRECT_PDF_FILE DIRECT_PDF_PROFILE
ignored=(--ignored)
targets=(--bin ollama-service)
absolute_path() {
    local p="$1"
    if command -v cygpath >/dev/null 2>&1; then
        (cd -- "$origin" && cygpath -aw -- "$p")
    elif [[ "$p" = /* ]]; then printf '%s\n' "$p"
    else printf '%s/%s\n' "$origin" "$p"; fi
}
mode_arg="${1:-}"
case "$mode_arg" in
    sequential|parallel_prepare|benchmark)
        if [[ $# -gt 2 ]]; then echo 'Usage: MODE [live_pdf_FILTER]' >&2; exit 2; fi
        filter="${2:-live_pdf_}" ;;
    --offline) filter=replay_pdf_; ignored=(); mode_arg=env ;;
    --unit) filter=''; ignored=(); targets=(--lib --bin ollama-service); mode_arg=env ;;
    --file)
        if [[ $# -lt 2 || $# -gt 3 || ! "${3:-full}" =~ ^(full|basic)$ ]]; then echo 'Usage: --file PATH [full|basic]' >&2; exit 2; fi
        export DIRECT_PDF_FILE="$(absolute_path "$2")"
        export DIRECT_PDF_PROFILE="${3:-full}"
        filter=direct_pdf_file; mode_arg=env ;;
    --request)
        if [[ $# -ne 2 ]]; then echo 'Usage: --request PATH.pb' >&2; exit 2; fi
        export DIRECT_PDF_REQUEST="$(absolute_path "$2")"
        filter=direct_pdf_file; mode_arg=env ;;
    -h|--help)
        printf '%s\n' 'Usage: ./run-pdf-test.sh [sequential|parallel_prepare|benchmark [live_pdf_FILTER] | live_pdf_FILTER | --offline | --unit | --file PATH [full|basic] | --request PATH.pb]'
        exit 0 ;;
    --*) echo "Unknown option: $1" >&2; exit 2 ;;
    *) filter="${1:-live_pdf_}"; mode_arg=env ;;
esac
if [[ "$mode_arg" == benchmark && "$filter" != live_pdf_* ]]; then
    printf 'benchmark requires a live_pdf_ test filter\n' >&2; exit 2
fi
{
    printf '[TEST RUN] started_utc=%s\n' "$(date -u '+%Y-%m-%dT%H:%M:%SZ')"
    printf '[TEST RUN] execution=%s filter=%s\n' "$mode_arg" "$filter"
} > "$log" || exit 1
cat "$log"
run_mode() {
    local mode="$1" tmp begin cargo_status tee_status result
    local -a statuses
    tmp=$(mktemp) || return 1
    begin=$SECONDS
    printf '\n[RUN MODE] mode=%s filter=%s\n' "$mode" "$filter" | tee -a "$log"
    (
        if [[ "$mode" == env ]]; then unset PDF_TEST_EXECUTION_MODE; else export PDF_TEST_EXECUTION_MODE="$mode"; fi
        args=(test --release "${targets[@]}")
        [[ -z "$filter" ]] || args+=("$filter")
        cargo "${args[@]}" -- "${ignored[@]}" --nocapture --test-threads=1
    ) 2>&1 | tee "$tmp" | tee -a "$log"
    statuses=("${PIPESTATUS[@]}")
    cargo_status=${statuses[0]}
    result=$cargo_status
    if (( statuses[1] != 0 || statuses[2] != 0 )); then result=1; fi
    if (( cargo_status == 0 )) && ! grep -Eq '^running [1-9][0-9]* tests?([[:space:]]|$)' "$tmp"; then
        printf '[TEST RUN ERROR] No tests executed; check the filter and installed test module.\n' | tee -a "$log"
        result=1
    fi
    printf '[RUN MODE DONE] mode=%s elapsed_sec=%s cargo_exit=%s exit_code=%s\n' "$mode" "$((SECONDS-begin))" "$cargo_status" "$result" | tee -a "$log"
    tee_status=${PIPESTATUS[1]}
    rm -f -- "$tmp"
    if (( tee_status != 0 )); then result=1; fi
    return "$result"
}
result=0
if [[ "$mode_arg" == benchmark ]]; then
    # Separate Rust processes; same test filter, fixture bytes and assertions.
    # Run both even if assertions fail in the first mode.
    run_mode sequential || result=$?
    run_mode parallel_prepare || result=$?
else
    run_mode "$mode_arg" || result=$?
fi
# Read the log BEFORE appending summaries, avoiding recursive duplicate rows.
summary=$(grep -E '^\[TEST (TIME|MEMORY)\]' "$log" || true)
comparison=''
if [[ "$mode_arg" == benchmark ]]; then
    comparison=$(awk '
    /^\[TEST TIME\]/ {
        delete kv
        for(i=3;i<=NF;i++){split($i,a,"=");kv[a[1]]=a[2]}
        key=kv["file"] "/" kv["profile"]
        if(kv["mode"]=="sequential"){s[key]=kv["elapsed_ms"];ss[key]=kv["status"]}
        if(kv["mode"]=="parallel_prepare"){p[key]=kv["elapsed_ms"];ps[key]=kv["status"]}
        keys[key]=1
    }
    END {
        for(k in keys) {
            if (!(k in s) || !(k in p) || s[k]<=0 || p[k]<=0) {
                printf "[BENCHMARK] %s incomplete\n",k; continue
            }
            printf "[BENCHMARK] %s sequential_sec=%.3f parallel_sec=%.3f speedup=%.3fx reduction_pct=%.2f sequential=%s parallel=%s%s\n",k,s[k]/1000,p[k]/1000,s[k]/p[k],100*(1-p[k]/s[k]),ss[k],ps[k],(ss[k]=="OK" && ps[k]=="OK" ? "" : " (quality check failed; timing only)")
        }
    }' "$log")
fi
{
    printf '\n[TEST TIMING SUMMARY]\n%s\n' "$summary"
    if [[ -n "$comparison" ]]; then printf '\n[BENCHMARK SUMMARY]\n%s\n' "$comparison"; fi
    printf '[TEST RUN] finished_utc=%s elapsed_sec=%s exit_code=%s\n' "$(date -u '+%Y-%m-%dT%H:%M:%SZ')" "$((SECONDS-start))" "$result"
} | tee -a "$log"
if (( PIPESTATUS[1] != 0 )); then result=1; fi
printf 'Report: %s\n' "$log"
exit "$result"
