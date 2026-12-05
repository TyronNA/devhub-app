#!/bin/sh
# Restart Dev Hub.app đã cài (bước cuối của release). Chat gọi script này thường là con của chính app:
# tắt app là kill_tree giết luôn cả nhánh ⇒ tự tách ra (subshell thoát, ppid = 1) rồi mới chờ + TERM.
# DELAY (mặc định 5 s) cho chat kịp gửi nốt câu trả lời trước khi app tắt.
APP="$HOME/Applications/Dev Hub.app"; BIN="$APP/Contents/MacOS/devhub"; LABEL="gui/$(id -u)/local.devhub.app"
LOG="${TMPDIR:-/tmp}/devhub-restart.log"
if [ "$1" != "--detached" ]; then
  ( nohup /bin/sh "$0" --detached >"$LOG" 2>&1 & )
  echo "restarting Dev Hub in ${DELAY:-5}s (log: $LOG)"; exit 0
fi
sleep "${DELAY:-5}"
for pid in $(pgrep -f "^$BIN\$"); do
  kill -TERM "$pid"
  # Tắt êm mất ~3.5 s (Shutdown chờ hub 3 s + 300 ms cho con cháu claude); quá 15 s mới KILL.
  i=0; while kill -0 "$pid" 2>/dev/null && [ $i -lt 75 ]; do sleep 0.2; i=$((i+1)); done
  kill -0 "$pid" 2>/dev/null && { echo "pid $pid ignored TERM, killing"; kill -KILL "$pid"; }
done
# Đang có LaunchAgent thì mở qua launchd để giữ relaunch-khi-crash; không thì `open` như bấm icon.
if launchctl print "$LABEL" >/dev/null 2>&1; then launchctl kickstart "$LABEL"; else open "$APP"; fi
sleep 3; pgrep -f "^$BIN\$" >/dev/null && echo "restarted OK" || echo "Dev Hub did not come back"
