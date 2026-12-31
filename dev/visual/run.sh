#!/bin/bash
# Runs the current source with invented data, its own sshd, fake tailscale, gcloud and docker, and saves
# screenshots to target/visual/shots. macOS only. usage: run.sh [steps-file ...]
# Without files, all of dev/visual/*.txt run at the same time, each in an app of its own.
# Steps: wait MS, size W H, key KEYSTROKE, type TEXT, hover X Y, click X Y, double X Y,
# drag X Y TO_X TO_Y, move X Y (while dragging), drop X Y, shot NAME. An app is stopped after 60 s.
# A file FILE.json beside FILE.txt is used instead of hosts.json. `open` is replaced by a program that
# changes the file, as an editor would.
set -euo pipefail
D=$(cd "$(dirname "$0")" && pwd); P=$(cd "$D/../.." && pwd); S=$P/target/visual
mkdir -p "$S/bin" "$S/ssh"
cp "$D/driver.rs" "$S/"
[ $# -gt 0 ] || set -- "$D"/*.txt
rsync -a --delete --exclude target --exclude .git --exclude .claude $P/ $S/src/
cd $S/src
sed -i '' 's/"font-kit", /"font-kit", "test-support", /' Cargo.toml
sed -i '' 's/^gpui = "0.3.0"/gpui = { version = "0.3.0", features = ["test-support"] }\nimage = "0.25"/' Cargo.toml
cat $S/driver.rs >> src/main.rs
python3 - <<'PY'
s=open('src/main.rs').read()
a="        cx.open_window(options, |window, cx| {"
assert a in s
s=s.replace(a,"        cx.open_window(options, |window, cx| { drive(window, cx);")
# In the background, so that what the user types meanwhile goes elsewhere.
a="        cx.activate(true);\n"
assert a in s
s=s.replace(a,"")
a="            ..Default::default()\n        };\n        cx.open_window"
assert a in s
s=s.replace(a,"            focus: false,\n"+a)
open('src/main.rs','w').write(s)
# The windows of these apps lie behind others, which must not take over what is dragged.
s=open('src/pages/files/drag_out.rs').read()
assert '!is_covered()' in s
open('src/pages/files/drag_out.rs','w').write(s.replace('!is_covered()','true'))
PY
export CARGO_TARGET_DIR=$S/target
cargo build >$S/build.log 2>&1 || { grep -E "^error" -A9 $S/build.log; exit 1; }
rm -rf $S/shots; mkdir -p $S/shots
[ -f $S/ssh/host ] || { ssh-keygen -q -t ed25519 -N '' -f $S/ssh/host; ssh-keygen -q -t ed25519 -N '' -f $S/ssh/user; cp $S/ssh/user.pub $S/ssh/authorized; }
cat > $S/ssh/sshd_config <<C
Port 22822
ListenAddress 127.0.0.1
HostKey $S/ssh/host
AuthorizedKeysFile $S/ssh/authorized
StrictModes no
UsePAM no
PasswordAuthentication yes
KbdInteractiveAuthentication no
PidFile none
SetEnv PATH=$S/server:/usr/bin:/bin
Subsystem sftp internal-sftp -d $S/remote
C
[ -f $S/ssh/locked ] || { ssh-keygen -q -t ed25519 -N 'secret' -f $S/ssh/locked; ssh-keygen -q -t ed25519 -N '' -f $S/ssh/other; }
cat > $S/ssh/config <<C
Host *.invalid
  HostName 127.0.0.1
  Port 1
Host unknown.example.com
  UserKnownHostsFile $S/ssh/empty
Host changed.example.com
  UserKnownHostsFile $S/ssh/changed
Host locked.example.com
  IdentityFile $S/ssh/locked
Host password.example.com
  IdentityFile $S/ssh/none
Host *
  HostName 127.0.0.1
  Port 22822
  User $USER
Host * !locked.example.com !password.example.com
  IdentityFile $S/ssh/user
Host *
  IdentitiesOnly yes
  IdentityAgent none
  UserKnownHostsFile $S/ssh/known
C
(cut -d' ' -f1,2 $S/ssh/host.pub | sed 's/^/[127.0.0.1]:22822 /') > $S/ssh/known
rm -f $S/ssh/empty; (cut -d' ' -f1,2 $S/ssh/other.pub | sed 's/^/[127.0.0.1]:22822 /') > $S/ssh/changed
cat > $S/bin/ssh <<T
#!/bin/sh
case "\$*" in *.invalid*) port=1;; *) port=22822;; esac
/usr/bin/ssh -F $S/ssh/config "\$@" | sed -e "s/^user .*/user $USER/" -e "s/^port .*/port \$port/"
T
rm -rf $S/remote $S/home; mkdir -p $S/remote/{backups,www,logs,"a folder with a name that is much longer than its column"} $S/home/{Documents,Downloads,Projects/site,Projects/a-rather-long-folder-name/with/more/folders/inside-of-it}
for i in 1 2 3 4 5 6; do head -c ${i}00000 /dev/zero > $S/remote/backups/db-2026-12-0$i.sql.gz; done
echo hi > $S/remote/notes.txt; echo x > "$S/remote/report-of-the-quarter-with-a-very-long-name-2026-12-24T18-02-11.final.v2.csv"; ln -s www $S/remote/current; echo hello > $S/home/notes.txt
head -c 90000000 /dev/zero > $S/home/release.tar; echo x > $S/home/Projects/site/index.html
mkdir -p $S/server $S/home/.ssh
cp $S/ssh/user $S/home/.ssh/google_compute_engine
(printf 'compute.42 '; cut -d' ' -f1,2 $S/ssh/host.pub) > $S/home/.ssh/google_compute_known_hosts
cat > $S/bin/gcloud <<T
#!/bin/bash
case "\$*" in
"projects list"*) echo '[{"projectId":"acme-shop","name":"Acme Shop"},{"projectId":"acme-warehouse","name":"acme-warehouse"},{"projectId":"blue-harbor-dev","name":"Blue Harbor"},{"projectId":"old-website","name":"Old website"},{"projectId":"sys-12345678901234567890123456","name":"create"}]' | sed 's/"name"/"lifecycleState":"ACTIVE","name"/g' ;;
*"instances list --project=acme-shop"*) echo '[{"name":"coolify","zone":"europe-west3-a","status":"RUNNING","networkInterfaces":[{"networkIP":"10.20.0.2"}]},{"name":"build-1","zone":"europe-west3-b","status":"TERMINATED","networkInterfaces":[{"networkIP":"10.20.0.9"}]},{"name":"api-1","zone":"europe-west1-b","status":"RUNNING","networkInterfaces":[{"networkIP":"10.20.0.4"}]}]' ;;
*"instances list"*) echo "ERROR: Compute Engine API has not been used in project" >&2; exit 1 ;;
*"instances describe"*) echo '{"id":"42","status":"RUNNING","metadata":{"items":[{"key":"enable-oslogin","value":"TRUE"}]}}' ;;
*describe-profile*) echo '{"posixAccounts":[{"username":"$USER"}]}' ;;
*start-iap-tunnel*) exec 3<>/dev/tcp/127.0.0.1/22822; cat <&3 & cat >&3; kill \$! ;;
esac
T
printf '#!/bin/sh\necho Linux\n' > $S/server/uname
cat > $S/server/docker <<'T'
#!/bin/sh
[ "$1" = ps ] && { echo 1; exit; }
cat <<J
container|/a1b2c3|postgres:18-alpine|shop|shop-db|a1b2c3|10.0.1.26,|5432/tcp,
container|/d4e5f6|redis:8-alpine|shop|shop-redis|d4e5f6|10.0.1.22,|6379/tcp,
container|/g7h8i9-20261224T221029|g7h8i9:0123456789abcdef0123456789abcdef01234567|shop|shop-api|g7h8i9-20261224T221029|10.0.1.47,|3000/tcp,
container|/coolify-db|postgres:15-alpine||||10.0.1.36,|5432/tcp,
container|/j1k2l3|mysql:8.4|warehouse|warehouse-db|j1k2l3|10.0.1.27,|3306/tcp,33060/tcp,
J
T
chmod +x $S/server/*
cat > $S/bin/tailscale <<'T'
#!/bin/sh
state=$XDG_CONFIG_HOME/exit-node; now=$(cat $state 2>/dev/null)
is() { [ "$now" = "$1" ] && echo true || echo false; }
case "$1" in
debug) echo "{\"ExitNodeIP\":\"$now\",\"ExitNodeAllowLANAccess\":true}" ;;
set) for arg; do case "$arg" in --exit-node=*) echo "${arg#*=}" > $state;; esac; done ;;
status) cat <<J
{"BackendState":"Running","Self":{"ID":"n0","HostName":"studio","DNSName":"studio.example.ts.net.","OS":"macOS","UserID":1,"TailscaleIPs":["127.0.0.1"],"Online":true},
"User":{"1":{"ID":1,"LoginName":"me@example.com"}},
"Peer":{"a":{"ID":"n1","HostName":"arch-box","DNSName":"arch-box.example.ts.net.","OS":"linux","UserID":1,"TailscaleIPs":["100.64.0.2"],"Online":true},
"b":{"ID":"n2","HostName":"office-pi","DNSName":"office-pi.example.ts.net.","OS":"linux","UserID":1,"TailscaleIPs":["100.64.0.3"],"Online":true,"ExitNodeOption":true,"ExitNode":$(is 100.64.0.3)},
"d":{"ID":"n4","HostName":"nas","DNSName":"nas.example.ts.net.","OS":"linux","UserID":1,"TailscaleIPs":["100.64.0.5"],"Online":true,"ExitNodeOption":true,"ExitNode":$(is 100.64.0.5)},
"c":{"ID":"n3","HostName":"old-laptop","DNSName":"old-laptop.example.ts.net.","OS":"windows","UserID":1,"TailscaleIPs":["100.64.0.4"],"Online":false}}}
J
;; *) exit 1;; esac
T
printf '#!/bin/sh\nfor file; do :; done; sleep 1; echo "a new line" >> "$file"\n' > $S/bin/open
chmod +x $S/bin/*
/usr/sbin/sshd -D -e -f $S/ssh/sshd_config 2>$S/sshd.log & sshd=$!
trap "kill $sshd 2>/dev/null" EXIT
run() { # Steps file
  local name=$(basename "$1" .txt) hosts="${1%.txt}.json"; local W=$S/run/$name
  rm -rf "$W"; mkdir -p "$W/cfg/milliways"; cp -R $S/home "$W/home"
  [ -f "$hosts" ] || hosts=$D/hosts.json
  cp "$hosts" "$W/cfg/milliways/hosts.json"
  env -u SSH_AUTH_SOCK HOME="$W/home" PATH="$S/bin:$PATH" XDG_CONFIG_HOME="$W/cfg" SHOTS=$S/shots STEPS="$1" \
    $S/target/debug/milliways >"$W/app.log" 2>&1 & local app=$!
  ( sleep 60; kill $app ) >/dev/null 2>&1 & local guard=$!
  local failed=0; wait $app || failed=1; kill $guard 2>/dev/null || true
  [ $failed = 0 ] || echo "$name ended with an error"
  sed "s/^/$name: /" "$W/app.log"
  return $failed
}
runs=()
for steps in "$@"; do run "$steps" & runs+=($!); done
failed=0
for one in "${runs[@]}"; do wait "$one" || failed=1; done
ls $S/shots
exit $failed
