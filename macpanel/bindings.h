// The two targets share these fixed-width IOCTL records and resource IDs.
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <winioctl.h>
#include <commctrl.h>
#include <prsht.h>
#include <cpl.h>
#include "../inc/macinfo.h"
#include "../macsnddrv/inc/macsnd_ioctl.h"
#include "ids.h"

static const ULONG QUERY_INFO = MAC_QUERY;
static const ULONG QUERY_USB = MAC_USB_QUERY;
static const ULONG GET_MIXER = IOCTL_MACSND_GET_MIXER;
static const ULONG SET_MIXER = IOCTL_MACSND_SET_MIXER;
static const ULONG GET_ROUTE = IOCTL_MACSND_GET_ROUTE;
static const ULONG SET_ROUTE = IOCTL_MACSND_SET_ROUTE;

// Keep the Rust NT4 property sheet layout checks tied to the original SDK.
static const ULONG ABI_PAGE = sizeof(PROPSHEETPAGEA);
static const ULONG ABI_SHEET = sizeof(PROPSHEETHEADERA);
static const ULONG ABI_INSERT = sizeof(TV_INSERTSTRUCTA);
static const ULONG ABI_DRAW = sizeof(DRAWITEMSTRUCT);
static const ULONG ABI_CPL = sizeof(CPLINFO);
