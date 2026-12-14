// Host test for ARC's C layout calculator against the shared expectation
// table. Build and run: tools/plan_test.sh
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "arcpartreq.h"
#include "../../inc/ata_capacity.h"
#include <assert.h>

static int check_case(int plain, const char* name, uint64_t disk, uint32_t nt, uint32_t* mac, uint32_t mac_count, int reject,
	uint32_t count, ARCPLAN_RANGE* want, int* want_index, int want_n) {
	ARCPART_VOLUME volumes[128] = { 0 };
	for (uint32_t i = 0; i < mac_count; i++) {
		strcpy(volumes[i].Name, "Test");
		volumes[i].Mib = mac[i];
		if (plain == 1 && !i) volumes[i].Kind = ArcPartMacOs9;
	}
	ARC_DISK_PLAN plan;
	int accepted = ArcPlanBuild(disk, nt, volumes, mac_count, &plan);
	assert(accepted == !reject);
	if (accepted && nt) {
		assert(plan.Mbr[1].Start == 2048 && plan.Mbr[1].Count == nt * 2048);
		assert(plan.Mbr[2].Start == plan.Apm[7].Start && plan.Mbr[2].Count == 65536);
		assert(plan.Mbr[3].Start + plan.Mbr[3].Count == (disk < 16777216 ? disk : 16777216));
	}
	ARCPLAN_RANGE got[64];
	uint32_t n = plain >= 0 ? ArcPlanPlain(disk, plain, mac, mac_count, got, 64) : ArcPlanLayout(disk, nt, mac, mac_count, got, 64);
	if (reject) {
		if (n == 0) return 0;
		printf("FAIL %s: expected reject, got %u entries\n", name, n);
		return 1;
	}
	assert(plan.Count == n && !memcmp(got, plan.Apm, n * sizeof(*got)));
	if (n != count) {
		printf("FAIL %s: expected %u entries, got %u\n", name, count, n);
		return 1;
	}
	for (int i = 0; i < want_n; i++) {
		ARCPLAN_RANGE g = got[want_index[i]];
		if (g.Start != want[i].Start || g.Count != want[i].Count) {
			printf("FAIL %s: entry %d is %llu/%llu, expected %llu/%llu\n", name, want_index[i],
				(unsigned long long)g.Start, (unsigned long long)g.Count,
				(unsigned long long)want[i].Start, (unsigned long long)want[i].Count);
			return 1;
		}
	}
	return 0;
}

static void check_roles(void) {
	ARCPART_VOLUME volumes[] = {
		{ "Mac OS X", 128, ArcPartHfs },
		{ "Linux bootstrap", 1, ArcPartLinuxBootstrap },
		{ "Linux root", 256, ArcPartLinuxRoot },
		{ "Linux swap", 1024, ArcPartLinuxSwap },
		{ "OpenBSD", 478, ArcPartOpenBsd },
	};
	ARC_DISK_PLAN plan;
	assert(ArcPlanBuild(4194304, 128, volumes, 5, &plan));
	assert(plan.FirstUser == 8 && plan.FirstDriver == 2);
	assert(ArcPlanBuild(4194304, 0, volumes, 5, &plan));
	assert(plan.FirstUser == 1 && plan.FirstDriver == 0);
	assert(!ArcPlanBuild(4194304, 0, NULL, 0, &plan));
	assert(!ArcPlanBuild(4194304, 0, volumes, 3, &plan));
	assert(!ArcPlanBuild(UINT64_MAX, 1, NULL, 0, &plan));
	assert(ArcPartValidRoles(volumes, 5));
	assert(!ArcPartValidRoles(volumes, 3));
	assert(!ArcPartValidRoles(volumes + 2, 3));
	volumes[3].Mib = 512;
	assert(!ArcPartValidRoles(volumes, 5));
	volumes[3].Mib = 1024;
	volumes[0].Kind = ArcPartOpenBsd;
	assert(!ArcPartValidRoles(volumes, 5));
	volumes[0].Kind = ArcPartMacOs9;
	assert(ArcPlanBuild(4194304, 0, volumes, 5, &plan));
	assert(plan.FirstUser == 4 && plan.FirstDriver == 1);
	memset(volumes[0].Name, 'x', sizeof(volumes[0].Name));
	assert(!ArcPlanBuild(4194304, 0, volumes, 5, &plan));
	volumes[0].Kind = 99;
	assert(!ArcPartValidRoles(volumes, 5));
}

static void check_capacity(void) {
	const uint32_t max28 = ATA_LBA28_MAX_COUNT;
	const uint16_t supported = 0x4400, enabled = 0x0400;
	assert(AtaCapacity(max28 - 1, 0, 0, 0) == max28 - 1);
	assert(!AtaCapacity(max28, 0, 0, 0));
	assert(!AtaCapacity(max28, supported, 0, max28 + 1));
	assert(!AtaCapacity(max28, 0xffff, enabled, max28 + 1));
	assert(!AtaCapacity(max28, supported, enabled, max28 - 1));
	assert(!AtaCapacity(100, supported, enabled, 101));
	assert(AtaCapacity(100, supported, enabled, 100) == 100);
	assert(AtaCapacity(max28, supported, enabled, max28 + 1) == max28 + 1);
	assert(AtaCapacity(max28, supported, enabled, UINT32_MAX) == UINT32_MAX);
	assert(!AtaCapacity(max28, supported, enabled, 1ULL << 32));
}

int main(int argc, char** argv) {
	check_capacity();
	check_roles();
	FILE* f = fopen(argc > 1 ? argv[1] : "tests/layout_cases.txt", "r");
	if (!f) {
		perror("layout_cases.txt");
		return 2;
	}
	char line[1024], name[128] = "";
	uint64_t disk = 0;
	uint32_t nt = 0, mac[128], mac_count = 0, count = 0;
	ARCPLAN_RANGE want[64];
	int plain = -1, want_index[64], want_n = 0, reject = 0, failures = 0, cases = 0;
	while (fgets(line, sizeof(line), f)) {
		if (line[0] == '#' || line[0] == '\n') continue;
		if (sscanf(line, "case %127s", name) == 1) {
			plain = -1;
			disk = nt = mac_count = count = 0;
			want_n = reject = 0;
		}
		else if (sscanf(line, "disk %llu", (unsigned long long*)&disk) == 1) {}
		else if (sscanf(line, "plain %d", &plain) == 1) {}
		else if (sscanf(line, "nt %u", &nt) == 1) {}
		else if (strncmp(line, "mac", 3) == 0) {
			char* p = line + 3;
			char* end;
			for (unsigned long v = strtoul(p, &end, 10); end != p; v = strtoul(p, &end, 10)) {
				mac[mac_count++] = (uint32_t)v;
				p = end;
			}
		}
		else if (strncmp(line, "reject", 6) == 0) reject = 1;
		else if (sscanf(line, "count %u", &count) == 1) {}
		else if (sscanf(line, "range %d %llu %llu", &want_index[want_n], (unsigned long long*)&want[want_n].Start,
			(unsigned long long*)&want[want_n].Count) == 3) want_n++;
		else if (strncmp(line, "end", 3) == 0) {
			cases++;
			failures += check_case(plain, name, disk, nt, mac, mac_count, reject, count, want, want_index, want_n);
		}
	}
	fclose(f);
	printf("%d cases, %d failed\n", cases, failures);
	return failures != 0;
}
