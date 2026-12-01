# Sourced by the scripts that test sebwatch.exe in a real Windows session on TCSBackEnd
# (test-windows-renderer, test-windows-shell): build the exe, then run a PowerShell script in a
# Remote Desktop session of a user made for the run (swtest-<time>): FreeRDP inside headless
# gamescope on yanglab16, so nothing shows anywhere. The machine is shared: the run touches only
# its own user, session, task and folder, removes them by name and SID, and checks they are gone.
# The game backend in the Administrator session is never touched.

# build_exe <logs> [patch command]: sets $exe, this run's sebwatch.exe in <logs> (two runs of one
# script don't share it), built from the repo's tracked files in a MinGW container (podman); the
# patch command gets the copy's folder first. Each source tree and patch has its own copy and
# Cargo target folder under cache/, built one run at a time: a build from another tree, or with
# another patch, never stands in for this one. The copy is synced by content: a file that changed
# gets a fresh time, so Cargo rebuilds it even when its time in the repo is older than the last
# build (a file changed after a snapshot, before Cargo compiled it).
build_exe() {
    local logs=$1; shift
    local cache=$HOME/t3-apps/SebWatch/cache
    mkdir -p "$logs"
    command -v podman >/dev/null || { echo "MISSING: podman (to build sebwatch.exe)"; exit 1; }
    command -v tcs-run >/dev/null || { echo "MISSING: tcs-run (yanglab16, for TCSBackEnd)"; exit 1; }
    [ -x "$cache/toolchain/rust/bin/cargo" ] || { echo "MISSING: $cache/toolchain"; exit 1; }
    local key
    key=$(printf '%s\n%s' "$repo" "$*" | sha1sum | cut -c1-12)
    local build=$cache/windows-test-$key
    exe=$logs/sebwatch-$(date +%Y%m%d_%H%M%S)-$$.exe
    mkdir -p "$build" /tmp/agent-locks
    {
        flock -w 3600 9 || { echo "FAIL build: no build lock in 1 h"; exit 1; }
        rm -rf "$build/stage" && mkdir -p "$build/stage" "$build/src"
        git -C "$repo" ls-files -z | (cd "$repo" && xargs -0 tar -c) | tar -x -C "$build/stage"
        rsync -r --checksum --delete "$build/stage/" "$build/src/" && rm -rf "$build/stage" ||
            { echo "FAIL build: source not synced"; exit 1; }
        if [ $# -gt 0 ]; then
            "$@" "$build/src" >"$logs/patch.log" 2>&1 || { echo "FAIL patch (see $logs/patch.log)"; exit 1; }
        fi
        if ! podman image exists localhost/sebwatch-mingw; then
            printf 'FROM docker.io/library/ubuntu:24.04\nRUN apt-get update && apt-get install -y --no-install-recommends gcc libc6-dev gcc-mingw-w64-x86-64 g++-mingw-w64-x86-64 binutils-mingw-w64-x86-64 ca-certificates && rm -rf /var/lib/apt/lists/*\n' |
                timeout 900 podman build -t localhost/sebwatch-mingw - >"$logs/image.log" 2>&1 || { echo "FAIL build image (see $logs/image.log)"; exit 1; }
        fi
        timeout 1200 podman run --rm --userns=keep-id -v "$cache:$cache" -w "$build/src" -e CARGO_HOME="$cache/cargo" \
            -e CARGO_TARGET_DIR="$build/target" -e PATH="$cache/toolchain/rust/bin:/usr/bin:/bin" \
            localhost/sebwatch-mingw cargo build --release --target x86_64-pc-windows-gnu -p sebwatch >"$logs/build.log" 2>&1 ||
            { echo "FAIL build (see $logs/build.log)"; exit 1; }
        cp "$build/target/x86_64-pc-windows-gnu/release/sebwatch.exe" "$exe" || { echo "FAIL build: exe not copied"; exit 1; }
    } 9>"/tmp/agent-locks/sebwatch-windows-build-$key.lock"
    echo "PASS build"
}

left() { # seconds until <SECONDS deadline>, at most 120 and at least 1: one tps call's limit
    local n=$(($1 - SECONDS))
    echo $((n > 120 ? 120 : n < 1 ? 1 : n))
}

tps() { # Windows PowerShell on TCSBackEnd, script on stdin, UTF-8 out
    local enc
    enc=$( (echo '[Console]::OutputEncoding=[Text.Encoding]::UTF8; $ProgressPreference="SilentlyContinue"'; cat) | iconv -t UTF-16LE | base64 -w0)
    timeout "${T:-120}" ssh TCSBackEnd "powershell -NoProfile -NonInteractive -OutputFormat Text -EncodedCommand $enc" | tr -d '\r'
}

# run_in_session <logs> <ps1> <check>...: under tcs-run (the lock held, the VPN up), copies
# $exe (as sebwatch.exe) and <ps1> to the run's folder and runs <ps1> there as the run's user, in its
# session at SCALE % (100). <ps1> gets the folder, writes one line per check to out\results.txt,
# each app's stderr to out\*.err, then out\done.txt; out\shot-ready.txt asks for a capture of the
# session, saved as <logs>/shot.png. Prints the results; returns 0 only if each <check> passed,
# none failed and the machine is left as found.
run_in_session() {
    local logs=$1 ps1=$2; shift 2
    # Cleanup first: a run that stops anywhere after this deletes its exe, and once its user
    # exists, the user too.
    sid= created= session_id= rdp= tunnel= cleanup_log=$logs/cleanup.log
    trap cleanup_session EXIT
    local tool
    for tool in gamescope xfreerdp iconv; do
        command -v $tool >/dev/null || { echo "MISSING: $tool (tcs-run's image)"; return 1; }
    done
    timeout 60 ssh -o BatchMode=yes TCSBackEnd 'echo ok' >/dev/null 2>&1 || { echo "MISSING: ssh TCSBackEnd fails"; return 1; }

    backend() { echo '(Get-Process TaikoLocalServer -ErrorAction SilentlyContinue | ForEach-Object { "pid $($_.Id)" }) -join ","' | tps; }
    local before
    before=$(backend)
    # This run's own user, folder and task: the machine is shared, so cleanup touches only these.
    name=swtest-$(date +%m%d%H%M%S)
    dir="C:\\$name"
    local pw script
    pw="Sw-$(head -c 12 /dev/urandom | base64 | tr -dc 'A-Za-z0-9')9!"
    script=$(basename "$ps1")
    # Named in the log, for a cleanup by hand if the network drops before this run's own.
    echo "user $name" >"$logs/setup.log"

    # The SID comes back the moment the user exists, so a setup that fails later still cleans up.
    # (awk reads to the end: closing the pipe early would cut the setup off.)
    sid=$(tps 2>>"$logs/setup.log" <<EOF | tee -a "$logs/setup.log" | awk '/^S-1-5-/ && !s { s = $0 } END { print s }'
if ((Get-LocalUser '$name' -ErrorAction SilentlyContinue) -or (Get-ScheduledTask -TaskName '$name' -ErrorAction SilentlyContinue) -or (Test-Path '$dir')) { throw 'exists' }
(New-LocalUser '$name' -Password (ConvertTo-SecureString '$pw' -AsPlainText -Force) -PasswordNeverExpires).SID.Value
Add-LocalGroupMember -SID S-1-5-32-555 -Member '$name'
New-Item -ItemType Directory '$dir\out' -Force | Out-Null
icacls '$dir' /grant '${name}:(OI)(CI)M' | Out-Null
EOF
)
    [ -n "$sid" ] || { echo "FAIL setup: no user made (see $logs/setup.log)"; return 1; }
    created=1
    # The VPN sometimes drops a 40 MB copy part way: three tries.
    local try
    for try in 1 2 3; do
        # A stalled copy ends after 5 min instead of holding the device.
        { timeout 300 scp -q "$exe" "TCSBackEnd:C:/$name/sebwatch.exe" && timeout 60 scp -q "$ps1" "TCSBackEnd:C:/$name/"; } 2>>"$logs/setup.log" && break
        [ $try = 3 ] && { echo "FAIL setup: copy failed 3 times (see $logs/setup.log)"; return 1; }
        sleep 10
    done

    # The run user's session, at the scale asked for.
    ssh -N -o ExitOnForwardFailure=yes -L 13389:127.0.0.1:3389 TCSBackEnd 2>"$logs/tunnel.log" & tunnel=$!
    for _ in $(seq 1 40); do ss -ltn | grep -q '127.0.0.1:13389 ' && break; sleep 0.5; done
    # The session as Remote Desktop sends it, after DWM composited it, captured when shot.req appears.
    # The root window of gamescope's Xwayland reads back nothing, so this reads FreeRDP's own window.
    local capture='
import sys
from Xlib import X, display
d = display.Display()
def biggest(w):
    best = (0, None)
    for c in w.query_tree().children:
        g = c.get_geometry()
        if c.get_attributes().map_state == X.IsViewable and g.width * g.height > best[0]:
            best = (g.width * g.height, c)
    return best[1]
w = biggest(d.screen().root)
g = w.get_geometry()
img = w.get_image(0, 0, g.width, g.height, X.ZPixmap, 0xFFFFFFFF).data
rgb = bytearray(g.width * g.height * 3)
rgb[0::3], rgb[1::3], rgb[2::3] = img[2::4], img[1::4], img[0::4]
open(sys.argv[1], "wb").write(b"P6 %d %d 255\n" % (g.width, g.height) + bytes(rgb))
print(w.get_wm_name(), g.width, g.height)
'
    rm -f "$logs/shot.req" "$logs/shot.png"
    gamescope --backend headless -W 1280 -H 800 -- bash -c '
        (while [ ! -e "$0/shot.req" ]; do sleep 1; done; python3 -c "$1" "$0/shot.ppm" >"$0/shot.log" 2>&1 &&
            magick "$0/shot.ppm" "$0/shot.png" 2>>"$0/shot.log"; rm -f "$0/shot.ppm") &
        shift 2; exec xfreerdp "$@"' "$logs" "$capture" _ /v:127.0.0.1:13389 /u:"$name" /p:"$pw" /cert:ignore /gdi:sw /timeout:60000 \
        /size:1280x800 /scale-desktop:"${SCALE:-100}" /audio-mode:none -clipboard >"$logs/freerdp.log" 2>&1 & rdp=$!
    local session=
    # FreeRDP's default 9 s gives up while a new user's first logon is still being set up; a
    # FreeRDP that gave up anyway ends the wait at once.
    # Bounded by time: each tps call can take 15 s over the VPN.
    local until=$((SECONDS + 300))
    while [ $SECONDS -lt $until ]; do
        kill -0 "$rdp" 2>/dev/null || { echo "FAIL session: FreeRDP exited (see $logs/freerdp.log)"; return 1; }
        session=$(echo "query user '$name' 2>\$null" | T=$(left "$until") tps)
        grep -qE 'Active|运行中' <<<"$session" && break
        sleep 5
    done
    grep -qE 'Active|运行中' <<<"$session" || { echo "FAIL session: no logon in 5 min (see $logs/freerdp.log)"; return 1; }
    # Logged on, but by this FreeRDP only if it is still there.
    kill -0 "$rdp" 2>/dev/null || { echo "FAIL session: FreeRDP exited (see $logs/freerdp.log)"; return 1; }
    # The session's ID: the first number on its line (the session name column can be empty).
    session_id=$(awk 'NR > 1 { for (i = 2; i <= NF; i++) if ($i ~ /^[0-9]+$/) { print $i; exit } }' <<<"$session")
    echo "$session" >"$logs/session.txt"
    echo "PASS session (scale ${SCALE:-100} %)"

    # The checks run in the run user's session, as that user.
    T=60 tps >>"$logs/setup.log" 2>&1 <<EOF
\$a = New-ScheduledTaskAction -Execute powershell.exe -Argument '-NoProfile -ExecutionPolicy Bypass -File $dir\\$script $dir'
\$p = New-ScheduledTaskPrincipal -UserId '$name' -LogonType Interactive
Register-ScheduledTask '$name' -Action \$a -Principal \$p | Out-Null
Start-ScheduledTask '$name'
EOF
    local shot= done= ready
    until=$((SECONDS + 600))
    while [ $SECONDS -lt $until ]; do
        ready=$(echo "\"\$(Test-Path $dir\\out\\shot-ready.txt) \$(Test-Path $dir\\out\\done.txt)\"" | T=$(left "$until") tps)
        if [ -z "$shot" ] && [[ $ready == True* ]]; then sleep 3; touch "$logs/shot.req"; shot=1; fi
        [[ $ready == *" True" ]] && { done=1; break; }
        sleep 5
    done
    sleep 3
    if [ -n "$shot" ]; then
        if [ -s "$logs/shot.png" ] && [ "$(magick "$logs/shot.png" -format '%[fx:maxima.r+maxima.g+maxima.b]' info: 2>/dev/null)" != 0 ]; then
            echo "INFO capture: $logs/shot.png (judge by eye)"
        else
            echo "SKIP capture: empty or none (see $logs/shot.log)"
        fi
    fi
    echo "Get-Content $dir\\out\\results.txt; Get-ChildItem $dir\\out\\*.err | ForEach-Object { \"== \$(\$_.Name)\"; Get-Content \$_ -Tail 20 }" |
        tps >"$logs/results.txt"
    grep -E '^(PASS|FAIL|SKIP|INFO) ' "$logs/results.txt"
    local status=0 check after
    if [ -z "$done" ]; then
        echo "FAIL run: not done in 10 min (see $logs/results.txt)"; status=1
        # Whether the task ran at all, and what the script left, before cleanup removes them.
        echo "Get-ScheduledTaskInfo '$name' | Format-List LastRunTime, LastTaskResult; Get-ScheduledTask '$name' | Format-List State; Get-ChildItem $dir -Recurse | Format-Table Length, LastWriteTime, FullName -AutoSize" |
            tps >"$logs/not-done.txt" 2>&1
        echo "INFO task and folder: $logs/not-done.txt"
    fi
    grep -qE '^FAIL ' "$logs/results.txt" && status=1
    # A run cut short passes nothing: every check must have said PASS.
    for check in "$@"; do
        grep -q "^PASS $check" "$logs/results.txt" || { echo "FAIL missing: $check"; status=1; }
    done

    trap - EXIT
    cleanup_session
    after=$(backend)
    if [ "$before" = "$after" ] && grep -q 'left: nothing' "$cleanup_log"; then
        echo "PASS as found (backend $after)"
    else
        echo "FAIL as found: backend '$before' -> '$after' (see $cleanup_log)"; status=1
    fi
    return $status
}

cleanup_session() {
    rm -f "${exe:-}"
    [ -n "${rdp:-}" ] && { pkill -P "$rdp" 2>/dev/null; kill "$rdp" 2>/dev/null; }
    [ -n "${tunnel:-}" ] && kill "$tunnel" 2>/dev/null
    rdp= tunnel=
    [ -n "$created" ] || return 0
    # Logging the session off ends every process the run started in it.
    T=900 tps >"$cleanup_log" 2>&1 <<EOF
\$name = '$name'; \$dir = '$dir'; \$sid = '$sid'; \$session = '$session_id'
Get-ScheduledTask -TaskName \$name -ErrorAction SilentlyContinue | Unregister-ScheduledTask -Confirm:\$false
# The session recorded at logon (or, if the run stopped before that, this run's user's), logged
# off only while it is still this user's.
\$line = (query user \$name 2>\$null) | Select-Object -Skip 1 -First 1
if (-not \$session -and \$line) { \$session = ((\$line.Trim() -split '\s+') | Where-Object { \$_ -match '^\d+\$' })[0] }
if (\$session -and (\$line -match "\s\$session\s")) { "logoff session \$session"; logoff \$session }
for (\$i = 0; \$i -lt 60 -and (Get-CimInstance Win32_UserProfile | Where-Object { \$_.SID -eq \$sid -and \$_.Loaded }); \$i++) { Start-Sleep 2 }
Get-CimInstance Win32_UserProfile | Where-Object SID -EQ \$sid | Remove-CimInstance
Get-LocalUser -SID \$sid -ErrorAction SilentlyContinue | Remove-LocalUser
Remove-Item -Recurse -Force \$dir -ErrorAction SilentlyContinue
\$left = @()
if (Get-ScheduledTask -TaskName \$name -ErrorAction SilentlyContinue) { \$left += 'task' }
if (Get-LocalUser -SID \$sid -ErrorAction SilentlyContinue) { \$left += 'user' }
if ((Get-CimInstance Win32_UserProfile | Where-Object SID -EQ \$sid)) { \$left += 'profile' }
if (Test-Path \$dir) { \$left += 'folder' }
"left: \$(if (\$left) { \$left -join ',' } else { 'nothing' })"
EOF
    created=
}
