package model

import (
	"testing"
	"time"
)

// vm.Now is the instant in the panel's zone. view.Render builds the weather
// axis from it, and the axis formats its hour labels in whatever zone it is
// handed -- in UTC it read "3 PM" under the NOW bar at 09:56 CST.
func TestBuildNowIsInThePanelZone(t *testing.T) {
	c := testConfig()
	c.Location.Timezone = "America/Chicago"
	now := time.Date(2026, 11, 12, 15, 56, 0, 0, time.UTC)

	vm := Build(now, c, nil, nil, nil, nil)
	if !vm.Now.Equal(now) {
		t.Errorf("vm.Now = %v, a different instant from %v", vm.Now, now)
	}
	if got := vm.Now.Format("15:04"); got != "09:56" {
		t.Errorf("vm.Now reads %s, want 09:56 in the configured zone", got)
	}
}
