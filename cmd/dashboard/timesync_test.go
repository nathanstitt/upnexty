package main

import (
	"context"
	"errors"
	"os"
	"reflect"
	"strings"
	"testing"
)

func TestSyncClockUsesTheFirstHostThatAnswers(t *testing.T) {
	var calls [][]string
	run := func(_ context.Context, name string, args ...string) error {
		calls = append(calls, append([]string{name}, args...))
		if args[1] == "down.example" {
			return errors.New("no route")
		}
		return nil
	}
	host, err := syncClock(context.Background(), run, []string{"down.example", "up.example", "unused.example"})
	if err != nil || host != "up.example" {
		t.Fatalf("syncClock = %q, %v; want up.example, nil", host, err)
	}
	want := [][]string{{"rdate", "-s", "down.example"}, {"rdate", "-s", "up.example"}}
	if !reflect.DeepEqual(calls, want) {
		t.Errorf("calls = %v, want %v", calls, want)
	}
}

func TestSyncClockReportsTheFailureWhenNoHostAnswers(t *testing.T) {
	run := func(context.Context, string, ...string) error { return errors.New("no route") }
	if _, err := syncClock(context.Background(), run, []string{"a.example", "b.example"}); err == nil ||
		!strings.Contains(err.Error(), "b.example") {
		t.Errorf("err = %v, want one naming the last host tried", err)
	}
	if _, err := syncClock(context.Background(), run, nil); err == nil {
		t.Error("err = nil with no hosts; the loop would report a sync that never happened")
	}
}

// A host that never answers must not stall the syncs after it.
func TestSyncClockBoundsEachHost(t *testing.T) {
	run := func(ctx context.Context, _ string, _ ...string) error {
		if _, ok := ctx.Deadline(); !ok {
			t.Error("rdate was run without a deadline")
		}
		return nil
	}
	if _, err := syncClock(context.Background(), run, []string{"a.example"}); err != nil {
		t.Fatal(err)
	}
}

// The boot-time sync and the hourly one must ask the same hosts.
func TestClockHostsMatchTheInitScript(t *testing.T) {
	raw, err := os.ReadFile("../../board/etc/init.d/S99wlan0")
	if err != nil {
		t.Fatal(err)
	}
	want := `RDATE_HOSTS="` + strings.Join(clockHosts, " ") + `"`
	if !strings.Contains(string(raw), want) {
		t.Errorf("S99wlan0 does not contain %s; clockHosts and RDATE_HOSTS have drifted apart", want)
	}
}
