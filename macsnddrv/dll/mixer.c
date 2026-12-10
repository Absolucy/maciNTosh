// WinMM Mixer (mxdMessage) implementation for macsnd.dll (Windows NT 4.0 PPC).
// Exposes Master Volume/Mute (hardware Screamer) and Wave Volume/Mute (software gain).
#include "macsnd_dll.h"

#define LINE_ID_DST_SPEAKERS    0x00000000u
#define LINE_ID_SRC_WAVE        0x00010000u

#define CTRL_ID_MASTER_VOL      0u
#define CTRL_ID_MASTER_MUTE     1u
#define CTRL_ID_WAVE_VOL        2u
#define CTRL_ID_WAVE_MUTE       3u

#define MAX_MIXER_CLIENTS       16u

typedef struct _MIXER_CLIENT {
    BOOL    InUse;
    HMIXER  hmx;
    DWORD   dwCallback;
    DWORD   dwInstance;
    DWORD   fdwOpen;
} MIXER_CLIENT;

static MIXER_CLIENT g_MixerClients[MAX_MIXER_CLIENTS];

VOID MacSndMixerNotifyControlChange(DWORD ControlId) {
    ULONG i;
    for (i = 0; i < MAX_MIXER_CLIENTS; i++) {
        if (g_MixerClients[i].InUse && g_MixerClients[i].dwCallback != 0) {
            DriverCallback(
                g_MixerClients[i].dwCallback,
                HIWORD(g_MixerClients[i].fdwOpen),
                (HDRVR)g_MixerClients[i].hmx,
                MM_MIXM_CONTROL_CHANGE,
                g_MixerClients[i].dwInstance,
                ControlId,
                0
                );
        }
    }
}

static MMRESULT MixerGetDevCaps(UINT uId, LPMIXERCAPSW pCaps, DWORD dwSize) {
    MIXERCAPSW caps;

    if (uId != 0) {
        return MMSYSERR_BADDEVICEID;
    }
    if (pCaps == NULL || dwSize == 0) {
        return MMSYSERR_INVALPARAM;
    }
    if (!MacSndIsPresent()) {
        return MMSYSERR_NODRIVER;
    }

    ZeroMemory(&caps, sizeof(caps));
    caps.wMid = MACSND_MID;
    caps.wPid = MACSND_PID_MIXER;
    caps.vDriverVersion = MACSND_DRV_VERSION;
    lstrcpynW(caps.szPname, MACSND_PRODUCT_NAME_W, MAXPNAMELEN);
    caps.fdwSupport = 0;
    caps.cDestinations = 1;

    CopyMemory(pCaps, &caps, (dwSize < sizeof(caps)) ? dwSize : sizeof(caps));
    return MMSYSERR_NOERROR;
}

static MMRESULT MixerOpen(UINT uId, PDWORD pUser, LPMIXEROPENDESC pDesc, DWORD fdwOpen) {
    ULONG i;

    if (uId != 0) {
        return MMSYSERR_BADDEVICEID;
    }
    if (pUser == NULL || pDesc == NULL) {
        return MMSYSERR_INVALPARAM;
    }
    if (!MacSndIsPresent()) {
        return MMSYSERR_NODRIVER;
    }

    for (i = 0; i < MAX_MIXER_CLIENTS; i++) {
        if (!g_MixerClients[i].InUse) {
            g_MixerClients[i].InUse = TRUE;
            g_MixerClients[i].hmx = pDesc->hmx;
            g_MixerClients[i].dwCallback = pDesc->dwCallback;
            g_MixerClients[i].dwInstance = pDesc->dwInstance;
            g_MixerClients[i].fdwOpen = fdwOpen;
            *pUser = (DWORD)&g_MixerClients[i];
            return MMSYSERR_NOERROR;
        }
    }

    return MMSYSERR_ALLOCATED;
}

static MMRESULT MixerClose(DWORD dwUser) {
    MIXER_CLIENT *c = (MIXER_CLIENT *)dwUser;
    if (c == NULL) {
        return MMSYSERR_INVALHANDLE;
    }
    ZeroMemory(c, sizeof(*c));
    return MMSYSERR_NOERROR;
}

static VOID FillSpeakersLine(LPMIXERLINEW pLine) {
    DWORD cb = pLine->cbStruct;
    ZeroMemory(pLine, sizeof(*pLine));
    pLine->cbStruct = cb;
    pLine->dwDestination = 0;
    pLine->dwSource = 0;
    pLine->dwLineID = LINE_ID_DST_SPEAKERS;
    pLine->fdwLine = MIXERLINE_LINEF_ACTIVE;
    pLine->dwComponentType = MIXERLINE_COMPONENTTYPE_DST_SPEAKERS;
    pLine->cChannels = 2;
    pLine->cConnections = 1;
    pLine->cControls = 2;
    lstrcpynW(pLine->szShortName, L"Volume", MIXER_SHORT_NAME_CHARS);
    lstrcpynW(pLine->szName, L"Volume Control", MIXER_LONG_NAME_CHARS);
    pLine->Target.dwType = MIXERLINE_TARGETTYPE_UNDEFINED;
    pLine->Target.wMid = MACSND_MID;
    pLine->Target.wPid = MACSND_PID_MIXER;
    pLine->Target.vDriverVersion = MACSND_DRV_VERSION;
    lstrcpynW(pLine->Target.szPname, MACSND_PRODUCT_NAME_W, MAXPNAMELEN);
}

static VOID FillWaveLine(LPMIXERLINEW pLine) {
    DWORD cb = pLine->cbStruct;
    ZeroMemory(pLine, sizeof(*pLine));
    pLine->cbStruct = cb;
    pLine->dwDestination = 0;
    pLine->dwSource = 0;
    pLine->dwLineID = LINE_ID_SRC_WAVE;
    pLine->fdwLine = MIXERLINE_LINEF_ACTIVE | MIXERLINE_LINEF_SOURCE;
    pLine->dwComponentType = MIXERLINE_COMPONENTTYPE_SRC_WAVEOUT;
    pLine->cChannels = 2;
    pLine->cConnections = 0;
    pLine->cControls = 2;
    lstrcpynW(pLine->szShortName, L"Wave", MIXER_SHORT_NAME_CHARS);
    lstrcpynW(pLine->szName, L"Wave", MIXER_LONG_NAME_CHARS);
    pLine->Target.dwType = MIXERLINE_TARGETTYPE_WAVEOUT;
    pLine->Target.dwDeviceID = 0;
    pLine->Target.wMid = MACSND_MID;
    pLine->Target.wPid = MACSND_PID_WAVEOUT;
    pLine->Target.vDriverVersion = MACSND_DRV_VERSION;
    lstrcpynW(pLine->Target.szPname, MACSND_PRODUCT_NAME_W, MAXPNAMELEN);
}

static MMRESULT MixerGetLineInfo(LPMIXERLINEW pLine, DWORD fdwInfo) {
    if (pLine == NULL || pLine->cbStruct < sizeof(MIXERLINEW)) {
        return MMSYSERR_INVALPARAM;
    }

    switch (fdwInfo & MIXER_GETLINEINFOF_QUERYMASK) {
    case MIXER_GETLINEINFOF_DESTINATION:
        if (pLine->dwDestination != 0) {
            return MIXERR_INVALLINE;
        }
        FillSpeakersLine(pLine);
        return MMSYSERR_NOERROR;

    case MIXER_GETLINEINFOF_SOURCE:
        if (pLine->dwDestination != 0 || pLine->dwSource != 0) {
            return MIXERR_INVALLINE;
        }
        FillWaveLine(pLine);
        return MMSYSERR_NOERROR;

    case MIXER_GETLINEINFOF_LINEID:
        if (pLine->dwLineID == LINE_ID_DST_SPEAKERS) {
            FillSpeakersLine(pLine);
            return MMSYSERR_NOERROR;
        }
        if (pLine->dwLineID == LINE_ID_SRC_WAVE) {
            FillWaveLine(pLine);
            return MMSYSERR_NOERROR;
        }
        return MIXERR_INVALLINE;

    case MIXER_GETLINEINFOF_COMPONENTTYPE:
        if (pLine->dwComponentType == MIXERLINE_COMPONENTTYPE_DST_SPEAKERS) {
            FillSpeakersLine(pLine);
            return MMSYSERR_NOERROR;
        }
        if (pLine->dwComponentType == MIXERLINE_COMPONENTTYPE_SRC_WAVEOUT) {
            FillWaveLine(pLine);
            return MMSYSERR_NOERROR;
        }
        return MIXERR_INVALLINE;

    case MIXER_GETLINEINFOF_TARGETTYPE:
        if (pLine->Target.dwType == MIXERLINE_TARGETTYPE_WAVEOUT) {
            FillWaveLine(pLine);
            return MMSYSERR_NOERROR;
        }
        return MIXERR_INVALLINE;

    default:
        return MMSYSERR_INVALFLAG;
    }
}

static VOID FillControl(LPMIXERCONTROLW c, DWORD ControlId) {
    ZeroMemory(c, sizeof(*c));
    c->cbStruct = sizeof(*c);
    c->dwControlID = ControlId;

    switch (ControlId) {
    case CTRL_ID_MASTER_VOL:
        c->dwControlType = MIXERCONTROL_CONTROLTYPE_VOLUME;
        c->fdwControl = 0;
        lstrcpynW(c->szShortName, L"Volume", MIXER_SHORT_NAME_CHARS);
        lstrcpynW(c->szName, L"Master Volume", MIXER_LONG_NAME_CHARS);
        c->Bounds.dwMinimum = 0;
        c->Bounds.dwMaximum = 65535;
        c->Metrics.cSteps = 16;
        break;

    case CTRL_ID_MASTER_MUTE:
        c->dwControlType = MIXERCONTROL_CONTROLTYPE_MUTE;
        c->fdwControl = MIXERCONTROL_CONTROLF_UNIFORM;
        lstrcpynW(c->szShortName, L"Mute", MIXER_SHORT_NAME_CHARS);
        lstrcpynW(c->szName, L"Master Mute", MIXER_LONG_NAME_CHARS);
        c->Bounds.dwMinimum = 0;
        c->Bounds.dwMaximum = 1;
        break;

    case CTRL_ID_WAVE_VOL:
        c->dwControlType = MIXERCONTROL_CONTROLTYPE_VOLUME;
        c->fdwControl = 0;
        lstrcpynW(c->szShortName, L"Wave Vol", MIXER_SHORT_NAME_CHARS);
        lstrcpynW(c->szName, L"Wave Volume", MIXER_LONG_NAME_CHARS);
        c->Bounds.dwMinimum = 0;
        c->Bounds.dwMaximum = 65535;
        c->Metrics.cSteps = 256;
        break;

    case CTRL_ID_WAVE_MUTE:
        c->dwControlType = MIXERCONTROL_CONTROLTYPE_MUTE;
        c->fdwControl = MIXERCONTROL_CONTROLF_UNIFORM;
        lstrcpynW(c->szShortName, L"Wave Mute", MIXER_SHORT_NAME_CHARS);
        lstrcpynW(c->szName, L"Wave Mute", MIXER_LONG_NAME_CHARS);
        c->Bounds.dwMinimum = 0;
        c->Bounds.dwMaximum = 1;
        break;
    }
}

static MMRESULT MixerGetLineControls(LPMIXERLINECONTROLSW pCtrls, DWORD fdwControls) {
    if (pCtrls == NULL || pCtrls->cbStruct < sizeof(MIXERLINECONTROLSW) ||
        pCtrls->pamxctrl == NULL || pCtrls->cbmxctrl < sizeof(MIXERCONTROLW)) {
        return MMSYSERR_INVALPARAM;
    }

    switch (fdwControls & MIXER_GETLINECONTROLSF_QUERYMASK) {
    case MIXER_GETLINECONTROLSF_ALL:
        if (pCtrls->cControls < 2) {
            return MMSYSERR_INVALPARAM;
        }
        if (pCtrls->dwLineID == LINE_ID_DST_SPEAKERS) {
            FillControl(&pCtrls->pamxctrl[0], CTRL_ID_MASTER_VOL);
            FillControl(&pCtrls->pamxctrl[1], CTRL_ID_MASTER_MUTE);
            return MMSYSERR_NOERROR;
        }
        if (pCtrls->dwLineID == LINE_ID_SRC_WAVE) {
            FillControl(&pCtrls->pamxctrl[0], CTRL_ID_WAVE_VOL);
            FillControl(&pCtrls->pamxctrl[1], CTRL_ID_WAVE_MUTE);
            return MMSYSERR_NOERROR;
        }
        return MIXERR_INVALLINE;

    case MIXER_GETLINECONTROLSF_ONEBYID:
        if (pCtrls->cControls < 1 || pCtrls->dwControlID > CTRL_ID_WAVE_MUTE) {
            return MIXERR_INVALCONTROL;
        }
        FillControl(&pCtrls->pamxctrl[0], pCtrls->dwControlID);
        return MMSYSERR_NOERROR;

    case MIXER_GETLINECONTROLSF_ONEBYTYPE:
        if (pCtrls->cControls < 1) {
            return MMSYSERR_INVALPARAM;
        }
        if (pCtrls->dwLineID == LINE_ID_DST_SPEAKERS) {
            if (pCtrls->dwControlType == MIXERCONTROL_CONTROLTYPE_VOLUME) {
                FillControl(&pCtrls->pamxctrl[0], CTRL_ID_MASTER_VOL);
                return MMSYSERR_NOERROR;
            }
            if (pCtrls->dwControlType == MIXERCONTROL_CONTROLTYPE_MUTE) {
                FillControl(&pCtrls->pamxctrl[0], CTRL_ID_MASTER_MUTE);
                return MMSYSERR_NOERROR;
            }
            return MIXERR_INVALCONTROL;
        }
        if (pCtrls->dwLineID == LINE_ID_SRC_WAVE) {
            if (pCtrls->dwControlType == MIXERCONTROL_CONTROLTYPE_VOLUME) {
                FillControl(&pCtrls->pamxctrl[0], CTRL_ID_WAVE_VOL);
                return MMSYSERR_NOERROR;
            }
            if (pCtrls->dwControlType == MIXERCONTROL_CONTROLTYPE_MUTE) {
                FillControl(&pCtrls->pamxctrl[0], CTRL_ID_WAVE_MUTE);
                return MMSYSERR_NOERROR;
            }
            return MIXERR_INVALCONTROL;
        }
        return MIXERR_INVALLINE;

    default:
        return MMSYSERR_INVALFLAG;
    }
}

static MMRESULT MixerGetControlDetails(LPMIXERCONTROLDETAILS pDet, DWORD fdwDetails) {
    MACSND_MIXER_STATE mx;
    ULONG ret = 0;

    if (pDet == NULL || pDet->cbStruct < sizeof(MIXERCONTROLDETAILS) || pDet->paDetails == NULL) {
        return MMSYSERR_INVALPARAM;
    }
    if ((fdwDetails & MIXER_GETCONTROLDETAILSF_QUERYMASK) != MIXER_GETCONTROLDETAILSF_VALUE) {
        return MMSYSERR_NOTSUPPORTED;
    }
    if (!MacSndQueryDevice(IOCTL_MACSND_GET_MIXER, NULL, 0, &mx, sizeof(mx), &ret) ||
        ret < sizeof(mx)) {
        return MMSYSERR_NODRIVER;
    }

    switch (pDet->dwControlID) {
    case CTRL_ID_MASTER_VOL:
    case CTRL_ID_WAVE_VOL: {
        LPMIXERCONTROLDETAILS_UNSIGNED u = (LPMIXERCONTROLDETAILS_UNSIGNED)pDet->paDetails;
        ULONG vl = (pDet->dwControlID == CTRL_ID_MASTER_VOL) ? mx.MasterVolLeft : mx.WaveVolLeft;
        ULONG vr = (pDet->dwControlID == CTRL_ID_MASTER_VOL) ? mx.MasterVolRight : mx.WaveVolRight;

        if (pDet->cbDetails < sizeof(MIXERCONTROLDETAILS_UNSIGNED)) {
            return MMSYSERR_INVALPARAM;
        }
        if (pDet->cChannels == 1) {
            u[0].dwValue = (vl > vr) ? vl : vr;
        } else if (pDet->cChannels == 2) {
            u[0].dwValue = vl;
            u[1].dwValue = vr;
        } else {
            return MMSYSERR_INVALPARAM;
        }
        return MMSYSERR_NOERROR;
    }

    case CTRL_ID_MASTER_MUTE:
    case CTRL_ID_WAVE_MUTE: {
        LPMIXERCONTROLDETAILS_BOOLEAN b = (LPMIXERCONTROLDETAILS_BOOLEAN)pDet->paDetails;
        if (pDet->cbDetails < sizeof(MIXERCONTROLDETAILS_BOOLEAN) || pDet->cChannels < 1) {
            return MMSYSERR_INVALPARAM;
        }
        b[0].fValue = (pDet->dwControlID == CTRL_ID_MASTER_MUTE) ? mx.MasterMute : mx.WaveMute;
        return MMSYSERR_NOERROR;
    }

    default:
        return MIXERR_INVALCONTROL;
    }
}

static MMRESULT MixerSetControlDetails(LPMIXERCONTROLDETAILS pDet, DWORD fdwDetails) {
    MACSND_MIXER_STATE mx;

    if (pDet == NULL || pDet->cbStruct < sizeof(MIXERCONTROLDETAILS) || pDet->paDetails == NULL) {
        return MMSYSERR_INVALPARAM;
    }
    if ((fdwDetails & MIXER_SETCONTROLDETAILSF_QUERYMASK) != MIXER_SETCONTROLDETAILSF_VALUE) {
        return MMSYSERR_NOTSUPPORTED;
    }

    ZeroMemory(&mx, sizeof(mx));

    switch (pDet->dwControlID) {
    case CTRL_ID_MASTER_VOL:
    case CTRL_ID_WAVE_VOL: {
        LPMIXERCONTROLDETAILS_UNSIGNED u = (LPMIXERCONTROLDETAILS_UNSIGNED)pDet->paDetails;
        ULONG vl, vr;

        if (pDet->cbDetails < sizeof(MIXERCONTROLDETAILS_UNSIGNED)) {
            return MMSYSERR_INVALPARAM;
        }
        if (pDet->cChannels == 1) {
            vl = vr = u[0].dwValue;
        } else if (pDet->cChannels == 2) {
            vl = u[0].dwValue;
            vr = u[1].dwValue;
        } else {
            return MMSYSERR_INVALPARAM;
        }

        if (pDet->dwControlID == CTRL_ID_MASTER_VOL) {
            mx.Mask = MACSND_MIX_MASTER_VOL;
            mx.MasterVolLeft = vl;
            mx.MasterVolRight = vr;
        } else {
            mx.Mask = MACSND_MIX_WAVE_VOL;
            mx.WaveVolLeft = vl;
            mx.WaveVolRight = vr;
        }
        break;
    }

    case CTRL_ID_MASTER_MUTE:
    case CTRL_ID_WAVE_MUTE: {
        LPMIXERCONTROLDETAILS_BOOLEAN b = (LPMIXERCONTROLDETAILS_BOOLEAN)pDet->paDetails;
        if (pDet->cbDetails < sizeof(MIXERCONTROLDETAILS_BOOLEAN) || pDet->cChannels < 1) {
            return MMSYSERR_INVALPARAM;
        }
        if (pDet->dwControlID == CTRL_ID_MASTER_MUTE) {
            mx.Mask = MACSND_MIX_MASTER_MUTE;
            mx.MasterMute = b[0].fValue ? 1u : 0u;
        } else {
            mx.Mask = MACSND_MIX_WAVE_MUTE;
            mx.WaveMute = b[0].fValue ? 1u : 0u;
        }
        break;
    }

    default:
        return MIXERR_INVALCONTROL;
    }

    if (!MacSndQueryDevice(IOCTL_MACSND_SET_MIXER, &mx, sizeof(mx), NULL, 0, NULL)) {
        return MMSYSERR_NODRIVER;
    }

    MacSndMixerNotifyControlChange(pDet->dwControlID);
    return MMSYSERR_NOERROR;
}

DWORD APIENTRY mxdMessage(
    UINT uId,
    UINT uMsg,
    DWORD dwUser,
    DWORD dwParam1,
    DWORD dwParam2
    )
{
    switch (uMsg) {
    case MXDM_INIT:
        return 0L;

    case MXDM_GETNUMDEVS:
        return MacSndIsPresent() ? 1u : 0u;

    case MXDM_GETDEVCAPS:
        return MixerGetDevCaps(uId, (LPMIXERCAPSW)dwParam1, dwParam2);

    case MXDM_OPEN:
        return MixerOpen(uId, (PDWORD)dwUser, (LPMIXEROPENDESC)dwParam1, dwParam2);

    case MXDM_CLOSE:
        return MixerClose(dwUser);

    case MXDM_GETLINEINFO:
        return MixerGetLineInfo((LPMIXERLINEW)dwParam1, dwParam2);

    case MXDM_GETLINECONTROLS:
        return MixerGetLineControls((LPMIXERLINECONTROLSW)dwParam1, dwParam2);

    case MXDM_GETCONTROLDETAILS:
        return MixerGetControlDetails((LPMIXERCONTROLDETAILS)dwParam1, dwParam2);

    case MXDM_SETCONTROLDETAILS:
        return MixerSetControlDetails((LPMIXERCONTROLDETAILS)dwParam1, dwParam2);

    default:
        return MMSYSERR_NOTSUPPORTED;
    }
}
