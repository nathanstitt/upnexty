package main

import (
	"context"
	"fmt"
	"log"
	"os/exec"
	"time"
)

// The board has no RTC and the image has no NTP daemon. S99wlan0 sets the
// clock with rdate once at boot and nothing touched it again, so it drifted:
// board 1 was 1m54s slow after 30 days up (2026-11-12), about 3.7s a day. The
// panel showed that as a clock two minutes behind and a chime two minutes
// late, however exactly the frame was timed.
//
// rdate speaks RFC 868, which carries whole seconds, so each sync is good to
// about a second. That is the accuracy this gives; it is not NTP.
const clockSyncInterval = time.Hour

// clockHosts is tried in order. Keep it the same as RDATE_HOSTS in
// board/etc/init.d/S99wlan0.
var clockHosts = []string{"time.nist.gov", "pool.ntp.org"}

// runFunc runs a command to completion. Injected so the tests need no rdate.
type runFunc func(ctx context.Context, name string, args ...string) error

func execRun(ctx context.Context, name string, args ...string) error {
	return exec.CommandContext(ctx, name, args...).Run()
}

// syncClock sets the system clock from the first host that answers and
// returns that host.
func syncClock(ctx context.Context, run runFunc, hosts []string) (string, error) {
	var last error
	for _, h := range hosts {
		// A bound on each host: rdate has no timeout of its own, and a
		// connection that never completes would stall every later sync.
		hctx, cancel := context.WithTimeout(ctx, 15*time.Second)
		err := run(hctx, "rdate", "-s", h)
		cancel()
		if err == nil {
			return h, nil
		}
		last = fmt.Errorf("rdate %s: %w", h, err)
	}
	if last == nil {
		last = fmt.Errorf("no time hosts configured")
	}
	return "", last
}

// clockSyncLoop re-sets the clock every interval, forever. The first sync is
// one interval after start, because S99wlan0 has just set the clock at boot.
//
// A failure is logged and retried at the next interval: with no network the
// clock simply keeps drifting, which is what it did before this existed.
func clockSyncLoop(run runFunc, hosts []string, interval time.Duration) {
	for {
		time.Sleep(interval)
		before := time.Now()
		if _, err := syncClock(context.Background(), run, hosts); err != nil {
			log.Printf("clock sync: %v", err)
			continue
		}
		// Round(0) drops the monotonic reading, so wall is how far the wall
		// clock moved; time.Since is how much time really passed. The
		// difference is the correction rdate applied.
		after := time.Now()
		wall := after.Round(0).Sub(before.Round(0))
		step := wall - after.Sub(before)
		if step < -2*time.Second || step > 2*time.Second {
			// Worth a line: an hour of drift is a fraction of a second, so a
			// step this size means something else moved the clock.
			log.Printf("clock sync: stepped %v", step.Round(time.Second))
		}
	}
}
