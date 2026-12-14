// Shared IOCTL interface between macsnd.sys (kernel) and macsnd.dll (WinMM user-mode).
#pragma once

#define MACSND_DEVICE_NAME_NT   L"\\Device\\MacSnd0"
#define MACSND_DOS_LINK_NT      L"\\DosDevices\\MacSnd0"
#define MACSND_USER_PATH_W      L"\\\\.\\MacSnd0"

// Custom FILE_DEVICE_SOUND IOCTLs (function codes 0x800+ are vendor-defined).
#define IOCTL_MACSND_GET_CAPS   CTL_CODE(FILE_DEVICE_SOUND, 0x800, METHOD_BUFFERED, FILE_ANY_ACCESS)
#define IOCTL_MACSND_OPEN_WAVE  CTL_CODE(FILE_DEVICE_SOUND, 0x801, METHOD_BUFFERED, FILE_WRITE_ACCESS)
#define IOCTL_MACSND_CLOSE_WAVE CTL_CODE(FILE_DEVICE_SOUND, 0x802, METHOD_BUFFERED, FILE_WRITE_ACCESS)
#define IOCTL_MACSND_SET_STATE  CTL_CODE(FILE_DEVICE_SOUND, 0x803, METHOD_BUFFERED, FILE_WRITE_ACCESS)
#define IOCTL_MACSND_GET_POS    CTL_CODE(FILE_DEVICE_SOUND, 0x804, METHOD_BUFFERED, FILE_ANY_ACCESS)
#define IOCTL_MACSND_GET_MIXER  CTL_CODE(FILE_DEVICE_SOUND, 0x805, METHOD_BUFFERED, FILE_ANY_ACCESS)
#define IOCTL_MACSND_SET_MIXER  CTL_CODE(FILE_DEVICE_SOUND, 0x806, METHOD_BUFFERED, FILE_ANY_ACCESS)

#define MACSND_STATE_PLAY       1u
#define MACSND_STATE_PAUSE      2u
#define MACSND_STATE_RESET      3u

#define MACSND_MIX_MASTER_VOL   0x00000001u
#define MACSND_MIX_MASTER_MUTE  0x00000002u
#define MACSND_MIX_WAVE_VOL     0x00000004u
#define MACSND_MIX_WAVE_MUTE    0x00000008u

typedef struct _MACSND_CAPS {
    ULONG Version;          // Driver version (0x0100 = 1.0)
    ULONG CodecRevision;    // AWACS/Screamer revision nibble
    ULONG CodecMfg;         // Codec manufacturer nibble (1 = Crystal)
    ULONG IsScreamer;       // Non-zero for Screamer codec
    ULONG HeadphonePlugged; // Current jack sense state
    ULONG Formats;          // Standard WAVE_FORMAT_* bitmask
} MACSND_CAPS, *PMACSND_CAPS;

typedef struct _MACSND_WAVE_FORMAT {
    ULONG SampleRate;       // 4000..48000 Hz
    ULONG Channels;         // 1 or 2
    ULONG BitsPerSample;    // 8 or 16
} MACSND_WAVE_FORMAT, *PMACSND_WAVE_FORMAT;

typedef struct _MACSND_POSITION {
    ULONG BytesPlayed;      // Source PCM bytes actually played out by hardware
    ULONG SamplesPlayed;    // Source PCM frames actually played out by hardware
    ULONG IsPlaying;        // Non-zero if actively streaming
    ULONG IsPaused;         // Non-zero if paused
} MACSND_POSITION, *PMACSND_POSITION;

typedef struct _MACSND_MIXER_STATE {
    ULONG Mask;             // MACSND_MIX_* flags for SET; ignored for GET
    ULONG MasterVolLeft;    // 0..65535
    ULONG MasterVolRight;   // 0..65535
    ULONG MasterMute;       // 0 or 1
    ULONG WaveVolLeft;      // 0..65535
    ULONG WaveVolRight;     // 0..65535
    ULONG WaveMute;         // 0 or 1
    ULONG HeadphonePlugged; // Read-only jack sense status
} MACSND_MIXER_STATE, *PMACSND_MIXER_STATE;

// Separate commands preserve the original WinMM mixer ABI.
#define IOCTL_MACSND_GET_ROUTE CTL_CODE(FILE_DEVICE_SOUND, 0x807, METHOD_BUFFERED, FILE_ANY_ACCESS)
#define IOCTL_MACSND_SET_ROUTE CTL_CODE(FILE_DEVICE_SOUND, 0x808, METHOD_BUFFERED, FILE_WRITE_ACCESS)
#define MACSND_AUTO 0
#define MACSND_SPEAKER 1
#define MACSND_HEADPHONE 2
