#!/bin/bash
set -u
repo_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
out="$repo_dir/build/device-comparison"
mkdir -p "$out"
chmod 700 "$out"
for ip in 10.10.50.112 10.10.50.239; do
  printf 'Collecting %s...\n' "$ip"
  ssh -o ConnectTimeout=10 "root@$ip" 'sh -s' >"$out/$ip.txt" 2>"$out/$ip.stderr" <<'REMOTE'
section() { printf '\n===== %s =====\n' "$1"; }
section identity
date -u
hostname
uname -a
uptime
cat /etc/os-release /proc/cmdline /proc/cpuinfo
section memory_and_storage
cat /proc/meminfo /proc/loadavg /proc/mtd
df -h
mount
section processes
ps w
cat /proc/modules
section deployment_checksums
md5sum /root/dashboard /root/health.sh /root/config.json /etc/init.d/* /lib/modules/*/kernel/drivers/net/wireless/*.ko 2>/dev/null
section build_version
if command -v strings >/dev/null 2>&1; then
  strings /root/dashboard | grep -E '(^go1\.[0-9]|^build[[:space:]]+(GOEXPERIMENT|GOARM|vcs\.(revision|time|modified))=)' | head -20
fi
section service_configuration
for f in /etc/default/dashboard /etc/default/watchdog /etc/default/lockupprobe /etc/init.d/S20watchdog /etc/init.d/S97lockupprobe /etc/init.d/S98health /etc/init.d/S99zdashboard; do
  if [ -f "$f" ]; then section "$f"; cat "$f"; fi
done
section watchdog_state
for f in /sys/class/watchdog/watchdog*/identity /sys/class/watchdog/watchdog*/state /sys/class/watchdog/watchdog*/status /sys/class/watchdog/watchdog*/bootstatus /sys/class/watchdog/watchdog*/timeout /sys/class/watchdog/watchdog*/timeleft; do
  if [ -r "$f" ]; then printf '%s: ' "$f"; cat "$f"; fi
done
section thermal_and_cpu
for f in /sys/class/thermal/thermal_zone*/type /sys/class/thermal/thermal_zone*/temp /sys/devices/system/cpu/cpufreq/policy*/scaling_governor /sys/devices/system/cpu/cpufreq/policy*/scaling_cur_freq /sys/devices/system/cpu/cpufreq/policy*/scaling_max_freq; do
  if [ -r "$f" ]; then printf '%s: ' "$f"; cat "$f"; fi
done
section dashboard_process
if [ -r /var/run/dashboard.pid ]; then
  pid=$(cat /var/run/dashboard.pid)
  cat "/proc/$pid/status" "/proc/$pid/limits" 2>/dev/null
  tr '\000' '\n' <"/proc/$pid/environ" 2>/dev/null | grep -E '^(GOGC|GOMEMLIMIT|GOMAXPROCS|GODEBUG|GOTRACEBACK|GOEXPERIMENT)='
  md5sum "/proc/$pid/exe" 2>/dev/null
fi
section reboot_history
for f in /root/health.log /root/health.log.1; do
  if [ -r "$f" ]; then section "$f markers"; grep -E 'UNCLEAN|clean stop|===|boot' "$f" | tail -100; fi
done
section health_recent
tail -2000 /root/health.log 2>/dev/null
section supervisor
tail -200 /root/supervisor.log 2>/dev/null
section dashboard_recent
tail -120 /root/dashboard.log 2>/dev/null
section previous_dashboard
tail -120 /root/dashboard.log.1 2>/dev/null
section crash_inventory
ls -l /root/crashes 2>/dev/null
grep -n -E 'fatal error:|panic:|SIGSEGV|runtime:|SIGBUS' /root/crashes/* 2>/dev/null | tail -100
section kernel_current
dmesg
section kernel_previous
for f in /sys/fs/pstore/*; do
  if [ -r "$f" ]; then section "$f"; cat "$f"; fi
done
section network_health
cat /proc/net/wireless /proc/net/dev
section interrupt_counts
cat /proc/interrupts
section end
REMOTE
  rc=$?
  if [ "$rc" -eq 0 ]; then
    printf 'Saved %s/%s.txt\n' "$out" "$ip"
  else
    printf 'SSH failed for %s (exit %s):\n' "$ip" "$rc"
    cat "$out/$ip.stderr"
  fi
done
printf '\nCollection finished: %s\n' "$out"
