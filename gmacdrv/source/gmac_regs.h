// Apple GMAC (SunGEM) Ethernet controller, Uni-North clock, KeyLargo GPIO, and MII PHY definitions.
#pragma once

// Supported PCI Vendor / Device IDs.
#define GMAC_PCI_VENDOR_APPLE           0x106Bu
#define GMAC_PCI_VENDOR_SUN             0x108Eu

#define GMAC_PCI_DEV_UNI_N_GMAC         0x0021u // Uni-North 1 (Sawtooth G4, slot-loading iMac G3, Cube, Pismo)
#define GMAC_PCI_DEV_PANGEA_GMAC        0x0024u // Pangea (2001 iMac G3, iBook G3)
#define GMAC_PCI_DEV_UNI_N_GMAC2        0x0032u // Uni-North 2 (Quicksilver, MDD, TiBook)
#define GMAC_PCI_DEV_K2_GMAC            0x004Cu // K2 (PowerMac G5)
#define GMAC_PCI_DEV_SHASTA_GMAC        0x0051u // Shasta
#define GMAC_PCI_DEV_INTREPID2_GMAC     0x006Bu // Intrepid 2
#define GMAC_PCI_DEV_SUN_GEM            0x2BADu
#define GMAC_PCI_DEV_SUN_RIO_GEM        0x1101u

// Apple MacIO (KeyLargo / Pangea / Intrepid) PCI IDs for PHY reset GPIO.
#define MACIO_PCI_DEV_KEYLARGO          0x0022u
#define MACIO_PCI_DEV_PANGEA            0x0025u
#define MACIO_PCI_DEV_INTREPID          0x003Eu

// Uni-North host bridge register block (big-endian MMIO at 0xF8000000).
#define UNINORTH_PHYS_BASE              0xF8000000u
#define UNINORTH_REG_VERSION            0x0000u
#define UNINORTH_REG_CLOCK_CNTL         0x0020u
#define UNINORTH_CLK_GMAC               0x00000002u

// KeyLargo GPIO for Ethernet PHY reset (1-byte register).
#define KEYLARGO_GPIO_0                 0x006Au
#define KL_GPIO_ETH_PHY_RESET           (KEYLARGO_GPIO_0 + 0x10u) // 0x7A
#define KEYLARGO_GPIO_OUTPUT_ENABLE     0x04u
#define KEYLARGO_GPIO_OUT_DATA          0x01u

// GMAC MMIO size we map (covers GREG, TXDMA, WOL, RXDMA, MAC, MIF, PCS up to 0x9FFF).
#define GMAC_MMIO_MAP_SIZE              0x10000u

// Global registers (0x0000 - 0x1010).
#define GREG_SEBSTATE                   0x0000u
#define GREG_CFG                        0x0004u
#define GREG_STAT                       0x000Cu
#define GREG_IMASK                      0x0010u
#define GREG_IACK                       0x0014u
#define GREG_STAT2                      0x001Cu
#define GREG_PCIESTAT                   0x1000u
#define GREG_PCIEMASK                   0x1004u
#define GREG_BIFCFG                     0x1008u
#define GREG_SWRST                      0x1010u

#define GREG_CFG_IBURST                 0x00000001u
#define GREG_CFG_TXDMALIM_SHIFT         1u
#define GREG_CFG_TXDMALIM_MASK          0x0000003Eu
#define GREG_CFG_RXDMALIM_SHIFT         6u
#define GREG_CFG_RXDMALIM_MASK          0x000007C0u
#define GREG_CFG_RONPAULBIT             0x00000800u
#define GREG_CFG_ENBUG2FIX              0x00001000u

#define GREG_STAT_TXINTME               0x00000001u
#define GREG_STAT_TXALL                 0x00000002u
#define GREG_STAT_TXDONE                0x00000004u
#define GREG_STAT_RXDONE                0x00000010u
#define GREG_STAT_RXNOBUF               0x00000020u
#define GREG_STAT_RXTAGERR              0x00000040u
#define GREG_STAT_PCS                   0x00002000u
#define GREG_STAT_TXMAC                 0x00004000u
#define GREG_STAT_RXMAC                 0x00008000u
#define GREG_STAT_MAC                   0x00010000u
#define GREG_STAT_MIF                   0x00020000u
#define GREG_STAT_PCIERR                0x00040000u
#define GREG_STAT_TXNR_MASK             0xFFF80000u
#define GREG_STAT_TXNR_SHIFT            19u

#define GREG_STAT_ABNORMAL ( \
    GREG_STAT_RXNOBUF | GREG_STAT_RXTAGERR | GREG_STAT_TXMAC | \
    GREG_STAT_RXMAC | GREG_STAT_MAC | GREG_STAT_PCIERR)
#define GREG_STAT_EVENTS ( \
    GREG_STAT_TXINTME | GREG_STAT_TXALL | GREG_STAT_RXDONE | GREG_STAT_ABNORMAL)

#define GREG_BIFCFG_M66EN               0x00000004u

#define GREG_SWRST_TXRST                0x00000001u
#define GREG_SWRST_RXRST                0x00000002u
#define GREG_SWRST_RSTOUT               0x00000004u

// TX DMA registers (0x2000 - 0x2118).
#define TXDMA_KICK                      0x2000u
#define TXDMA_CFG                       0x2004u
#define TXDMA_DBLOW                     0x2008u
#define TXDMA_DBHI                      0x200Cu
#define TXDMA_PCNT                      0x2024u
#define TXDMA_TXDONE                    0x2100u
#define TXDMA_FSZ                       0x2118u

#define TXDMA_CFG_ENABLE                0x00000001u
#define TXDMA_CFG_RINGSZ_32             0x00000000u
#define TXDMA_CFG_RINGSZ_64             0x00000002u
#define TXDMA_CFG_RINGSZ_128            0x00000004u
#define TXDMA_CFG_FTHRESH_MAX           (0x7FFu << 10)
#define TXDMA_CFG_PMODE                 0x00200000u

// Wake-on-LAN registers (0x3000 - 0x3010).
#define WOL_WAKECSR                     0x3010u

// RX DMA registers (0x4000 - 0x4120).
#define RXDMA_CFG                       0x4000u
#define RXDMA_DBLOW                     0x4004u
#define RXDMA_DBHI                      0x4008u
#define RXDMA_PCNT                      0x4018u
#define RXDMA_PTHRESH                   0x4020u
#define RXDMA_KICK                      0x4100u
#define RXDMA_DONE                      0x4104u
#define RXDMA_BLANK                     0x4108u
#define RXDMA_FSZ                       0x4120u

#define RXDMA_CFG_ENABLE                0x00000001u
#define RXDMA_CFG_RINGSZ_32             0x00000000u
#define RXDMA_CFG_RINGSZ_64             0x00000002u
#define RXDMA_CFG_RINGSZ_128            0x00000004u
#define RXDMA_CFG_FBOFF_SHIFT           10u
#define RXDMA_CFG_CSUMOFF_SHIFT         13u
#define RXDMA_CFG_FTHRESH_128           0x01000000u

#define RXDMA_PTHRESH_OFF_MASK          0x000001FFu
#define RXDMA_PTHRESH_ON_SHIFT          12u
#define RXDMA_PTHRESH_ON_MASK           0x001FF000u

#define RXDMA_BLANK_IPKTS_MASK          0x000001FFu
#define RXDMA_BLANK_ITIME_SHIFT         12u
#define RXDMA_BLANK_ITIME_MASK          0x000FF000u

// MAC registers (0x6000 - 0x6134).
#define MAC_TXRST                       0x6000u
#define MAC_RXRST                       0x6004u
#define MAC_SNDPAUSE                    0x6008u
#define MAC_TXSTAT                      0x6010u
#define MAC_RXSTAT                      0x6014u
#define MAC_CSTAT                       0x6018u
#define MAC_TXMASK                      0x6020u
#define MAC_RXMASK                      0x6024u
#define MAC_MCMASK                      0x6028u
#define MAC_TXCFG                       0x6030u
#define MAC_RXCFG                       0x6034u
#define MAC_MCCFG                       0x6038u
#define MAC_XIFCFG                      0x603Cu
#define MAC_IPG0                        0x6040u
#define MAC_IPG1                        0x6044u
#define MAC_IPG2                        0x6048u
#define MAC_STIME                       0x604Cu
#define MAC_MINFSZ                      0x6050u
#define MAC_MAXFSZ                      0x6054u
#define MAC_PASIZE                      0x6058u
#define MAC_JAMSIZE                     0x605Cu
#define MAC_ATTLIM                      0x6060u
#define MAC_MCTYPE                      0x6064u
#define MAC_ADDR0                       0x6080u
#define MAC_ADDR1                       0x6084u
#define MAC_ADDR2                       0x6088u
#define MAC_ADDR3                       0x608Cu
#define MAC_ADDR4                       0x6090u
#define MAC_ADDR5                       0x6094u
#define MAC_ADDR6                       0x6098u
#define MAC_ADDR7                       0x609Cu
#define MAC_ADDR8                       0x60A0u
#define MAC_AFILT0                      0x60A4u
#define MAC_AFILT1                      0x60A8u
#define MAC_AFILT2                      0x60ACu
#define MAC_AF21MSK                     0x60B0u
#define MAC_AF0MSK                      0x60B4u
#define MAC_HASH0                       0x60C0u
#define MAC_NCOLL                       0x6100u
#define MAC_FASUCC                      0x6104u
#define MAC_ECOLL                       0x6108u
#define MAC_LCOLL                       0x610Cu
#define MAC_DTIMER                      0x6110u
#define MAC_PATMPS                      0x6114u
#define MAC_RFCTR                       0x6118u
#define MAC_LERR                        0x611Cu
#define MAC_AERR                        0x6120u
#define MAC_FCSERR                      0x6124u
#define MAC_RXCVERR                     0x6128u
#define MAC_RANDSEED                    0x6130u

#define MAC_TXRST_CMD                   0x00000001u
#define MAC_RXRST_CMD                   0x00000001u

#define MAC_TXSTAT_XMIT                 0x00000001u
#define MAC_TXSTAT_URUN                 0x00000002u
#define MAC_TXSTAT_MPE                  0x00000004u
#define MAC_RXSTAT_RCV                  0x00000001u
#define MAC_RXSTAT_OFLW                 0x00000002u

#define MAC_TXCFG_ENAB                  0x00000001u
#define MAC_TXCFG_ICS                   0x00000002u
#define MAC_TXCFG_ICOLL                 0x00000004u
#define MAC_TXCFG_EIPG0                 0x00000008u
#define MAC_TXCFG_NGU                   0x00000010u
#define MAC_TXCFG_TCE                   0x00000200u

#define MAC_RXCFG_ENAB                  0x00000001u
#define MAC_RXCFG_SFCS                  0x00000004u
#define MAC_RXCFG_PROM                  0x00000008u
#define MAC_RXCFG_PGRP                  0x00000010u
#define MAC_RXCFG_HFE                   0x00000020u
#define MAC_RXCFG_RCE                   0x00000100u

#define MAC_MCCFG_SPE                   0x00000001u
#define MAC_MCCFG_RPE                   0x00000002u

#define MAC_XIFCFG_OE                   0x00000001u
#define MAC_XIFCFG_LBCK                 0x00000002u
#define MAC_XIFCFG_DISE                 0x00000004u
#define MAC_XIFCFG_GMII                 0x00000008u
#define MAC_XIFCFG_LLED                 0x00000020u
#define MAC_XIFCFG_FLED                 0x00000040u

// MIF (MDIO) registers (0x6200 - 0x621C).
#define MIF_FRAME                       0x620Cu
#define MIF_CFG                         0x6210u
#define MIF_STATUS                      0x6218u

#define MIF_CFG_PSELECT                 0x00000001u
#define MIF_CFG_POLL                    0x00000002u
#define MIF_CFG_BBMODE                  0x00000004u
#define MIF_CFG_MDI0                    0x00000100u
#define MIF_CFG_MDI1                    0x00000200u

#define MIF_FRAME_ST_VAL                (1u << 30)
#define MIF_FRAME_OP_WRITE              (1u << 28)
#define MIF_FRAME_OP_READ               (2u << 28)
#define MIF_FRAME_PHYAD_SHIFT           23u
#define MIF_FRAME_PHYAD_MASK            0x0F800000u
#define MIF_FRAME_REGAD_SHIFT           18u
#define MIF_FRAME_REGAD_MASK            0x007C0000u
#define MIF_FRAME_TAMSB                 0x00020000u
#define MIF_FRAME_TALSB                 0x00010000u
#define MIF_FRAME_DATA_MASK             0x0000FFFFu

// PCS registers (0x9000 - 0x905C).
#define PCS_MIISTAT                     0x9004u
#define PCS_ISTAT                       0x9018u
#define PCS_DMODE                       0x9050u
#define PCS_DMODE_MGM                   0x00000004u

// Standard MII PHY registers.
#define MII_BMCR                        0x00u
#define MII_BMSR                        0x01u
#define MII_PHYSID1                     0x02u
#define MII_PHYSID2                     0x03u
#define MII_ADVERTISE                   0x04u
#define MII_LPA                         0x05u
#define MII_CTRL1000                    0x09u
#define MII_STAT1000                    0x0Au

#define BMCR_SPEED1000                  0x0040u
#define BMCR_FULLDPLX                   0x0100u
#define BMCR_ANRESTART                  0x0200u
#define BMCR_ISOLATE                    0x0400u
#define BMCR_PDOWN                      0x0800u
#define BMCR_ANENABLE                   0x1000u
#define BMCR_SPEED100                   0x2000u
#define BMCR_RESET                      0x8000u

#define BMSR_LSTATUS                    0x0004u
#define BMSR_ANEGCAPABLE                0x0008u
#define BMSR_ANEGCOMPLETE               0x0020u
#define BMSR_ESTATEN                    0x0100u

#define ADVERTISE_10HALF                0x0020u
#define ADVERTISE_10FULL                0x0040u
#define ADVERTISE_100HALF               0x0080u
#define ADVERTISE_100FULL               0x0100u
#define ADVERTISE_PAUSE_CAP             0x0400u
#define ADVERTISE_ALL                   0x01E0u

#define LPA_10HALF                      0x0020u
#define LPA_10FULL                      0x0040u
#define LPA_100HALF                     0x0080u
#define LPA_100FULL                     0x0100u
#define LPA_PAUSE_CAP                   0x0400u

#define CTRL1000_HALF                   0x0100u
#define CTRL1000_FULL                   0x0200u
#define STAT1000_HALF                   0x0400u
#define STAT1000_FULL                   0x0800u

// Broadcom & Marvell PHY specific registers (Apple GMAC boards).
#define MII_BCM5201_INTERRUPT           0x1Au
#define MII_BCM5201_MULTIPHY            0x1Eu
#define MII_BCM5201_MULTIPHY_SERIALMODE 0x0002u
#define MII_BCM5201_MULTIPHY_SUPERISO   0x0008u

#define MII_BCM5221_TEST                0x1Fu
#define MII_BCM5221_TEST_SHADOW_EN      0x0080u
#define MII_BCM5221_SHDOW_AUX_STAT2     0x1Bu
#define MII_BCM5221_SHDOW_AUX_STAT2_APD 0x0020u
#define MII_BCM5221_SHDOW_AUX_MODE4     0x1Au
#define MII_BCM5221_SHDOW_AUX_MODE4_LP  0x0004u
#define MII_BCM5241_SHDOW_AUX_MODE4_SB  0x0008u

#define MII_BCM5400_AUXCONTROL          0x18u
#define MII_BCM5400_AUXCONTROL_PWR10BT  0x0004u
#define MII_BCM5400_AUXSTATUS           0x19u
#define MII_BCM5400_AUXSTATUS_LM_MASK   0x0700u
#define MII_BCM5400_AUXSTATUS_LM_SHIFT  8u

#define MII_MARVELL_SPEC_CTRL           0x10u
#define MII_MARVELL_SPEC_CTRL_MDIX      0x0060u
#define MII_MARVELL_SPEC_STATUS         0x11u
#define MII_MARVELL_SPEC_STATUS_1000    0x8000u
#define MII_MARVELL_SPEC_STATUS_100     0x4000u
#define MII_MARVELL_SPEC_STATUS_FD      0x2000u
#define MII_MARVELL_SPEC_STATUS_RES     0x0800u

// TX/RX 64-bit descriptor word halves (written as two 32-bit LE words: lo at +0, hi at +4).
// TX descriptor control_word:
#define TXD_LO_BUFSZ_MASK               0x00007FFFu
#define TXD_LO_EOF                      0x40000000u
#define TXD_LO_SOF                      0x80000000u
#define TXD_HI_INTME                    0x00000001u

// RX descriptor status_word:
#define RXD_LO_BUFSZ_MASK               0x7FFF0000u
#define RXD_LO_BUFSZ_SHIFT              16u
#define RXD_LO_OWN                      0x80000000u
#define RXD_HI_BAD_CRC                  0x40000000u
