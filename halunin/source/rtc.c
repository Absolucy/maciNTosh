// Real-Time Clock support via Mac99 VIA-PMU (1904 epoch <-> NT 1970 epoch).
#include "halp.h"

// Seconds between Jan 1, 1904 (Mac epoch) and Jan 1, 1970 (Unix epoch).
#define MAC_TO_UNIX_EPOCH_OFFSET    2082844800u

NTHALAPI BOOLEAN HalQueryRealTimeClock(OUT PTIME_FIELDS TimeFields) {
    ULONG macSec, unixSec;
    LARGE_INTEGER ntTime;

    if (TimeFields == NULL) {
        return FALSE;
    }

    macSec = HalpPxiRtcRead();
    unixSec = (macSec >= MAC_TO_UNIX_EPOCH_OFFSET)
        ? (macSec - MAC_TO_UNIX_EPOCH_OFFSET)
        : 0u;

    RtlSecondsSince1970ToTime(unixSec, &ntTime);
    RtlTimeToTimeFields(&ntTime, TimeFields);
    return TRUE;
}

NTHALAPI BOOLEAN HalSetRealTimeClock(IN PTIME_FIELDS TimeFields) {
    LARGE_INTEGER ntTime;
    ULONG unixSec = 0;

    if (TimeFields == NULL) {
        return FALSE;
    }

    if (!RtlTimeFieldsToTime(TimeFields, &ntTime)) {
        return FALSE;
    }
    if (!RtlTimeToSecondsSince1970(&ntTime, &unixSec)) {
        return FALSE;
    }

    HalpPxiRtcWrite(unixSec + MAC_TO_UNIX_EPOCH_OFFSET);
    return TRUE;
}
