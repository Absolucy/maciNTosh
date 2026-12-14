#pragma once
#include "arcpartreq.h"

bool ArcRecoveryCheck(void);
void ArcRecoverySubmit(const ARCPART_REQUEST* Req, const char* (*CheckHandle)(const ARCPART_REQUEST*, ULONG));
