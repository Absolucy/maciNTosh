// Apple Mac-IO (KeyLargo / Pangea / Intrepid) discovery and Phase 0/1 mapping.
#include "halp.h"
#include <string.h>

ULONG HalpMacIoPhys = 0;
PVOID HalpMacIoBase = NULL;
static BOOLEAN s_MacIoPhase1Mapped = FALSE;

static PCONFIGURATION_COMPONENT_DATA HalpFindConfigNode(
    PCONFIGURATION_COMPONENT_DATA Node,
    CONFIGURATION_CLASS Class,
    CONFIGURATION_TYPE Type,
    const char *Identifier
    )
{
    PCONFIGURATION_COMPONENT_DATA found;

    if (Node == NULL) {
        return NULL;
    }

    if (Node->ComponentEntry.Class == Class &&
        Node->ComponentEntry.Type == Type &&
        Node->ComponentEntry.Identifier != NULL &&
        strcmp(Node->ComponentEntry.Identifier, Identifier) == 0) {
        return Node;
    }

    found = HalpFindConfigNode(Node->Child, Class, Type, Identifier);
    if (found != NULL) {
        return found;
    }
    return HalpFindConfigNode(Node->Sibling, Class, Type, Identifier);
}

BOOLEAN HalpGetMacIoPhysicalAddress(
    IN PLOADER_PARAMETER_BLOCK LoaderBlock,
    OUT PBOOLEAN FoundOther OPTIONAL
    )
{
    PCONFIGURATION_COMPONENT_DATA node;

    if (FoundOther != NULL) {
        *FoundOther = FALSE;
    }

    if (HalpMacIoPhys != 0u) {
        return TRUE;
    }

    if (LoaderBlock != NULL && LoaderBlock->ConfigurationRoot != NULL) {
        node = HalpFindConfigNode(
            LoaderBlock->ConfigurationRoot,
            AdapterClass,
            MultiFunctionAdapter,
            IDENTIFIER_MIO
            );
        if (node != NULL && node->ConfigurationData != NULL) {
            PCM_PARTIAL_RESOURCE_LIST resList = (PCM_PARTIAL_RESOURCE_LIST)node->ConfigurationData;
            ULONG i;
            for (i = 0; i < resList->Count; i++) {
                PCM_PARTIAL_RESOURCE_DESCRIPTOR desc = &resList->PartialDescriptors[i];
                if (desc->Type == CmResourceTypeMemory) {
                    if (desc->u.Memory.Start.LowPart == MACIO_DEFAULT_PHYS) {
                        HalpMacIoPhys = MACIO_DEFAULT_PHYS;
                        return TRUE;
                    }
                    if (FoundOther != NULL) {
                        *FoundOther = TRUE;
                    }
                }
            }
        }
    }

    // Fallback: Mac99 KeyLargo/Pangea/Intrepid always maps at 0x80000000.
    HalpMacIoPhys = MACIO_DEFAULT_PHYS;
    return TRUE;
}

BOOLEAN HalpEnsureCompatibleSystem(IN PLOADER_PARAMETER_BLOCK LoaderBlock) {
    BOOLEAN foundOther = FALSE;

    if (!HalpGetMacIoPhysicalAddress(LoaderBlock, &foundOther)) {
        HalDisplayString((PUCHAR)"HAL: Incompatible system (Mac-IO controller not found).\n");
        KeBugCheck(MISMATCHED_HAL);
    }

    if (RUNTIME_BLOCK[RUNTIME_HAS_CUDA] != NULL) {
        HalDisplayString((PUCHAR)"HAL: CUDA-based Mac detected; use halgoss instead of halunin.\n");
        KeBugCheck(MISMATCHED_HAL);
    }

    return TRUE;
}

BOOLEAN HalpInitMacIo0(VOID) {
    if (HalpMacIoPhys == 0u) {
        HalpMacIoPhys = MACIO_DEFAULT_PHYS;
    }
    if (HalpMacIoBase == NULL) {
        HalpMacIoBase = KePhase0MapIo(HalpMacIoPhys, MACIO_PHASE0_MAP_SIZE);
    }
    return HalpMacIoBase != NULL;
}

BOOLEAN HalpInitMacIo1(VOID) {
    if (!s_MacIoPhase1Mapped) {
        if (HalpMacIoBase != NULL) {
            KePhase0DeleteIoMap(HalpMacIoPhys, MACIO_PHASE0_MAP_SIZE);
            HalpMacIoBase = NULL;
        }
        s_MacIoPhase1Mapped = TRUE;
    }
    return TRUE;
}

BOOLEAN HalpMapIoSpace(VOID) {
    if (!HalpMapMpicSpace1()) {
        return FALSE;
    }
    if (!HalpMapEsccRegs()) {
        return FALSE;
    }
    if (!HalpInitializeDisplay1()) {
        return FALSE;
    }
    HalpInitMacIo1();
    HalpInitializePciBus();
    return TRUE;
}
