#pragma once

// PMU force-control registers are not U-mode writable on S31. Active WiFi
// does not use these cleanup writes; omit them in the Xous build.
#include "hal/pmu_ll.h"
#define pmu_ll_hp_set_memory_no_isolate(hw, iso) ((void)0)
#define pmu_ll_hp_set_memory_power_up(hw, pu) ((void)0)
#define pmu_ll_hp_set_power_force_power_up(hw, domain, pu) ((void)0)
#define pmu_ll_hp_set_power_force_no_reset(hw, domain, nr) ((void)0)
#define pmu_ll_hp_set_power_force_no_isolate(hw, domain, ni) ((void)0)
#define pmu_ll_hp_set_power_force_power_down(hw, domain, pd) ((void)0)
#define pmu_ll_hp_set_power_force_isolate(hw, domain, iso) ((void)0)
#define pmu_ll_hp_set_power_force_reset(hw, domain, rst) ((void)0)
#define pmu_ll_lp_set_power_force_power_up(hw, pu) ((void)0)
#define pmu_ll_lp_set_power_force_no_reset(hw, nr) ((void)0)
#define pmu_ll_lp_set_power_force_no_isolate(hw, ni) ((void)0)
#define pmu_ll_lp_set_power_force_power_down(hw, pd) ((void)0)
#define pmu_ll_lp_set_power_force_isolate(hw, iso) ((void)0)
#define pmu_ll_lp_set_power_force_reset(hw, rst) ((void)0)
