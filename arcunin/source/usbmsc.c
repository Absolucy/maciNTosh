/*
 * This file is part of the libpayload project.
 *
 * Copyright (C) 2008 coresystems GmbH
 *
 * Redistribution and use in source and binary forms, with or without
 * modification, are permitted provided that the following conditions
 * are met:
 * 1. Redistributions of source code must retain the above copyright
 *    notice, this list of conditions and the following disclaimer.
 * 2. Redistributions in binary form must reproduce the above copyright
 *    notice, this list of conditions and the following disclaimer in the
 *    documentation and/or other materials provided with the distribution.
 * 3. The name of the author may not be used to endorse or promote products
 *    derived from this software without specific prior written permission.
 *
 * THIS SOFTWARE IS PROVIDED BY THE AUTHOR AND CONTRIBUTORS ``AS IS'' AND
 * ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
 * IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE
 * ARE DISCLAIMED.  IN NO EVENT SHALL THE AUTHOR OR CONTRIBUTORS BE LIABLE
 * FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
 * DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS
 * OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION)
 * HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT
 * LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY
 * OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF
 * SUCH DAMAGE.
 */

#include <stdio.h>
#include "usb.h"
#include "usbmsc.h"
#include "usbdisk.h"

#include "pxi.h"

#define htonl(x) __builtin_bswap32(x)
#define ntohl(x) __builtin_bswap32(x)
#define htonw(x) __builtin_bswap16(x)

enum {
	msc_subclass_rbc = 0x1,
	msc_subclass_mmc2 = 0x2,
	msc_subclass_qic157 = 0x3,
	msc_subclass_ufi = 0x4,
	msc_subclass_sff8070i = 0x5,
	msc_subclass_scsitrans = 0x6
};

static const char *msc_subclass_strings[7] = {
	"(none)",
	"RBC",
	"MMC-2",
	"QIC-157",
	"UFI",
	"SFF-8070i",
	"SCSI transparent"
};
enum {
	msc_proto_cbi_wcomp = 0x0,
	msc_proto_cbi_wocomp = 0x1,
	msc_proto_bulk_only = 0x50
};
static const char *msc_protocol_strings[0x51] = {
	"Control/Bulk/Interrupt protocol (with command completion interrupt)",
	"Control/Bulk/Interrupt protocol (with no command completion interrupt)",
	0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
	0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
	0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
	0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
	0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
	"Bulk-Only Transport"
};


// setupldr's FAT code reads directories 512 bytes at a time and \PPC is 160
// sectors long, so every file open rescans it, at ~25 ms per USB command.
// small reads come out of 4 KB lines; bigger ones go straight through.
#define MSC_CACHE_LINES 32
#define MSC_CACHE_LINE_BYTES 4096

struct msc_cache_line {
	int valid;
	unsigned int first;
	u8 data[MSC_CACHE_LINE_BYTES];
};

struct msc_cache {
	int victim;
	struct msc_cache_line lines[MSC_CACHE_LINES];
};

static void
usb_msc_destroy (usbdev_t *dev)
{
	if (usbdisk_remove)
		usbdisk_remove (dev);
	// init bails out before allocating data for unsupported interfaces
	if (dev->data)
		free (MSC_INST (dev)->cache);
	free (dev->data);
	dev->data = 0;
}

static void
usb_msc_poll (usbdev_t *dev)
{
}

const int DEV_RESET = 0xff;
const int GET_MAX_LUN = 0xfe;

const unsigned int cbw_signature = 0x43425355;
const unsigned int csw_signature = 0x53425355;

typedef struct {
	unsigned int dCBWSignature;
	unsigned int dCBWTag;
	unsigned int dCBWDataTransferLength;
	unsigned char bmCBWFlags;
	unsigned long bCBWLUN:4;
	unsigned long:4;
	unsigned long bCBWCBLength:5;
	unsigned long:3;
	unsigned char CBWCB[31 - 15];
} __attribute__ ((packed)) cbw_t;

typedef struct {
	unsigned int dCSWSignature;
	unsigned int dCSWTag;
	unsigned int dCSWDataResidue;
	unsigned char bCSWStatus;
} __attribute__ ((packed)) csw_t;

enum { SYNC_UNSUPPORTED = 2 };
static int
sense_invalid_opcode (usbdev_t *dev);

static void
reset_transport (usbdev_t *dev)
{
	dev_req_t dr;
	memset (&dr, 0, sizeof (dr));
	dr.bmRequestType = 0;
	dr.data_dir = host_to_device;
#ifndef QEMU
	dr.req_type = class_type;
	dr.req_recp = iface_recp;
#endif
	dr.bRequest = DEV_RESET;
	dr.wValue = 0;
	dr.wIndex = 0;
	dr.wLength = 0;
	dev->controller->control (dev, OUT, sizeof (dr), &dr, 0, 0);
	clear_stall (MSC_INST (dev)->bulk_in);
	clear_stall (MSC_INST (dev)->bulk_out);
}

/* device may stall this command, so beware! */
static int
get_max_luns (usbdev_t *dev)
{
	unsigned char luns = 75;
	dev_req_t dr;
	dr.bmRequestType = 0;
	dr.data_dir = device_to_host;
#ifndef QEMU
	dr.req_type = class_type;
	dr.req_recp = iface_recp;
#endif
	dr.bRequest = GET_MAX_LUN;
	dr.wValue = 0;
	dr.wIndex = 0;
	dr.wLength = 1;
	if (dev->controller->control (dev, IN, sizeof (dr), &dr, 1, &luns)) {
		luns = 0;	// assume only 1 lun if req fails
	}
	return luns;
}

int tag;
int lun = 0;

static void
wrap_cbw (cbw_t *cbw, int datalen, cbw_direction dir, const u8 *cmd,
	  int cmdlen)
{
	memset (cbw, 0, sizeof (cbw_t));

	cbw->dCBWSignature = cbw_signature;
	cbw->dCBWTag = tag++;
	cbw->bCBWLUN = lun;	// static value per device

	cbw->dCBWDataTransferLength = datalen;
	cbw->bmCBWFlags = dir;
	memcpy (cbw->CBWCB, cmd, cmdlen);
	cbw->bCBWCBLength = cmdlen;
}

static int
get_csw (endpoint_t *ep, csw_t *csw)
{
	memset (csw, 0, sizeof (*csw));
	if (ep->dev->controller->bulk (ep, sizeof (csw_t), (u8 *) csw, 1)) {
		clear_stall (ep);
		if (ep->dev->controller->bulk (ep, sizeof (csw_t), (u8 *) csw, 1)) {
			clear_stall (ep);
			return 1;
		}
	}
	return 0;
}

static int
execute_command (usbdev_t *dev, cbw_direction dir, const u8 *cb, int cblen,
		 u8 *buf, int buflen)
{
	cbw_t cbw;
	csw_t csw;

	int always_succeed = 0;
	if ((cb[0] == 0x1b) && (cb[4] == 1)) {	//start command, always succeed
		always_succeed = 1;
	}
	wrap_cbw (&cbw, buflen, dir, cb, cblen);
	if (dev->controller->
	    bulk (MSC_INST (dev)->bulk_out, sizeof (cbw), (u8 *) &cbw, 0)) {
		reset_transport (dev);
		return 1;
	}
	mdelay (5);
	if (buflen > 0) {
		if (dir == cbw_direction_data_in) {
			if (dev->controller->
			    bulk (MSC_INST (dev)->bulk_in, buflen, buf, 0)) {
				reset_transport (dev);
				return 1;
			}
		} else {
			if (dev->controller->
			    bulk (MSC_INST (dev)->bulk_out, buflen, buf, 0)) {
				reset_transport (dev);
				return 1;
			}
		}
	}
	if (get_csw (MSC_INST (dev)->bulk_in, &csw)) {
		reset_transport (dev);
		return 1;
	}
	if (always_succeed == 1) {
		// return success, regardless of message
		return 0;
	}
	if (csw.dCSWSignature != csw_signature || csw.dCSWTag != cbw.dCBWTag || csw.bCSWStatus == 2) {
		// invalid CSW or phase error, reset transport
		reset_transport (dev);
		return 1;
	}
	if (csw.bCSWStatus == 0) {
		if (csw.dCSWDataResidue && (cb[0] == 0x28 || cb[0] == 0x2a || cb[0] == 0x25 ||
		    cb[0] == 0x03 || cb[0] == 0x1a || cb[0] == 0x35)) return 1;
		return 0;
	}
	// error "check condition" or reserved error (avoid infinite recursion if REQUEST_SENSE itself failed)
	if (cb[0] != 0x03) {
		int unsupported = sense_invalid_opcode (dev);
		if (cb[0] == 0x35 && csw.bCSWStatus == 1 && !csw.dCSWDataResidue && unsupported)
			return SYNC_UNSUPPORTED;
	}
	return 1;
}

typedef struct {
	unsigned char command;	//0
	unsigned char res1;	//1
	unsigned int block;	//2-5
	unsigned char res2;	//6
	unsigned short numblocks;	//7-8
	unsigned char res3;	//9 - the block is 10 bytes long
} __attribute__ ((packed)) cmdblock_t;

typedef struct {
	unsigned char command;	//0
	unsigned char res1;	//1
	unsigned char res2;	//2
	unsigned char res3;	//3
	unsigned char lun;	//4
	unsigned char res4;	//5
} __attribute__ ((packed)) cmdblock6_t;

/**
 * Like readwrite_blocks, but for soft-sectors of 512b size. Converts the
 * start and count from 512b units.
 * Start and count must be aligned so that they match the native
 * sector size.
 *
 * @param dev device to access
 * @param start first sector to access
 * @param n number of sectors to access
 * @param dir direction of access: cbw_direction_data_in == read, cbw_direction_data_out == write
 * @param buf buffer to read into or write from. Must be at least n*512 bytes
 * @return 0 on success, 1 on failure
 */
int
readwrite_blocks_512 (usbdev_t *dev, int start, int n,
	cbw_direction dir, u8 *buf)
{
	int blocksize_divider = MSC_INST(dev)->blocksize / 512;
	return readwrite_blocks (dev, start / blocksize_divider,
		n / blocksize_divider, dir, buf);
}

static int
transfer_blocks (usbdev_t *dev, int start, int n, cbw_direction dir, u8 *buf)
{
	cmdblock_t cb;
	memset (&cb, 0, sizeof (cb));
	if (dir == cbw_direction_data_in) {
		// read
		cb.command = 0x28;
	} else {
		// write
		cb.command = 0x2a;
	}
	cb.block = htonl (start);
	cb.numblocks = htonw (n);

	return execute_command (dev, dir, (u8 *) &cb, sizeof (cb), buf,
				n * MSC_INST(dev)->blocksize);
}

static struct msc_cache_line *
cache_find (struct msc_cache *cache, unsigned int first)
{
	int i;
	for (i = 0; i < MSC_CACHE_LINES; i++) {
		if (cache->lines[i].valid && cache->lines[i].first == first)
			return &cache->lines[i];
	}
	return 0;
}

static int
read_cached (usbdev_t *dev, unsigned int start, int n, u8 *buf)
{
	unsigned int bs = MSC_INST (dev)->blocksize;
	unsigned int line_blocks = MSC_CACHE_LINE_BYTES / bs;
	struct msc_cache *cache = MSC_INST (dev)->cache;

	if (!cache) {
		cache = calloc (1, sizeof (*cache));
		if (!cache)
			return transfer_blocks (dev, start, n, cbw_direction_data_in, buf);
		MSC_INST (dev)->cache = cache;
	}

	while (n > 0) {
		unsigned int first = start - start % line_blocks;
		unsigned int off = start - first;
		unsigned int count = line_blocks - off;
		struct msc_cache_line *line = cache_find (cache, first);

		if (count > (unsigned int) n)
			count = n;
		if (!line) {
			// the last partial line of the disk can't be filled with one 4 KB read
			if (first + line_blocks > MSC_INST (dev)->numblocks)
				return transfer_blocks (dev, start, n, cbw_direction_data_in, buf);
			line = &cache->lines[cache->victim];
			cache->victim = (cache->victim + 1) % MSC_CACHE_LINES;
			line->valid = 0;
			int err = transfer_blocks (dev, first, line_blocks, cbw_direction_data_in, line->data);
			if (err)
				return err;
			line->valid = 1;
			line->first = first;
		}
		memcpy (buf, line->data + off * bs, count * bs);
		buf += count * bs;
		start += count;
		n -= count;
	}
	return 0;
}

/**
 * Reads or writes a number of sequential blocks on a USB storage device.
 * As it uses the READ(10) SCSI-2 command, it's limited to storage devices
 * of at most 2TB. It assumes sectors of 512 bytes.
 *
 * @param dev device to access
 * @param start first sector to access
 * @param n number of sectors to access
 * @param dir direction of access: cbw_direction_data_in == read, cbw_direction_data_out == write
 * @param buf buffer to read into or write from. Must be at least n*sectorsize bytes
 * @return 0 on success, 1 on failure
 */
int
readwrite_blocks (usbdev_t *dev, int start, int n, cbw_direction dir, u8 *buf)
{
	unsigned int bs = MSC_INST (dev)->blocksize;
	struct msc_cache *cache = MSC_INST (dev)->cache;

	if (dir == cbw_direction_data_out) {
		// every write to the stick (arcpart, recovery) goes through here
		if (cache) {
			int i;
			for (i = 0; i < MSC_CACHE_LINES; i++)
				cache->lines[i].valid = 0;
		}
	} else if (bs && bs <= MSC_CACHE_LINE_BYTES && n * bs < MSC_CACHE_LINE_BYTES) {
		return read_cached (dev, start, n, buf);
	}
	return transfer_blocks (dev, start, n, dir, buf);
}

// Clear contingent allegiance. Only current fixed-format sense 05/20/00
// establishes that the command itself is unsupported.
static int
sense_invalid_opcode (usbdev_t *dev)
{
	u8 buf[18] = { 0 };
	const u8 cmd[6] = { 0x03, 0, 0, 0, sizeof(buf), 0 };
	if (execute_command(dev, cbw_direction_data_in, cmd, sizeof(cmd), buf, sizeof(buf)))
		return 0;
	return (buf[0] & 0x7f) == 0x70 && (buf[2] & 0x0f) == 5 && buf[7] >= 6 &&
		buf[12] == 0x20 && buf[13] == 0;
}

int usb_msc_sync(usbdev_t *dev) {
	cmdblock_t cb = { .command = 0x35 }; // SYNCHRONIZE CACHE (10)
	int status = execute_command(dev, cbw_direction_data_out, (u8 *)&cb, sizeof(cb), NULL, 0);
	if (status != SYNC_UNSUPPORTED) return status;

	// Some write-through sticks reject SYNCHRONIZE CACHE. Require a
	// complete current caching page with WCE clear before readback.
	u8 page[24];
	memset(page, 0xff, sizeof(page));
	const u8 mode[6] = { 0x1a, 0, 0x08, 0, sizeof(page), 0 };
	if (execute_command(dev, cbw_direction_data_in, mode, sizeof(mode), page, sizeof(page)))
		return 1;
	if (page[0] != sizeof(page) - 1 || page[3] != 0 || (page[4] & 0x7f) != 8 ||
		page[5] != 0x12 || (page[6] & 4)) return 1;
	return 0;
}

static int
test_unit_ready (usbdev_t *dev)
{
	cmdblock6_t cb;
	memset (&cb, 0, sizeof (cb));	// full initialization for T-U-R
	return execute_command (dev, cbw_direction_data_out, (u8 *) &cb,
				sizeof (cb), 0, 0);
}

static int
spin_up (usbdev_t *dev)
{
	cmdblock6_t cb;
	memset (&cb, 0, sizeof (cb));
	cb.command = 0x1b;
	cb.lun = 1;
	return execute_command (dev, cbw_direction_data_out, (u8 *) &cb,
				sizeof (cb), 0, 0);
}

static void
read_capacity (usbdev_t *dev)
{
	cmdblock_t cb;
	memset (&cb, 0, sizeof (cb));
	cb.command = 0x25;	// read capacity
	u8 buf[8];

	usb_debug ("Reading capacity of mass storage device.\n");
	int count = 0;
	while ((count++ < 20)
	       &&
	       (execute_command
		(dev, cbw_direction_data_in, (u8 *) &cb, sizeof (cb), buf,
		 8) == 1));
	if (count >= 20) {
		// still not successful, assume 2tb in 512byte sectors, which is just the same garbage as any other number, but probably more usable.
		printf ("  assuming 2 TB with 512-byte sectors as READ CAPACITY didn't answer.\n");
		MSC_INST (dev)->numblocks = 0xffffffff;
		MSC_INST (dev)->blocksize = 512;
	} else {
		MSC_INST (dev)->numblocks = ntohl (*(u32 *) buf) + 1;
		MSC_INST (dev)->blocksize = ntohl (*(u32 *) (buf + 4));
	}
	printf ("  %d %d-byte sectors (%d MB)\n", MSC_INST (dev)->numblocks,
		MSC_INST (dev)->blocksize,
		MSC_INST (dev)->numblocks * MSC_INST (dev)->blocksize / 1000 / 1000);
}

void
usb_msc_init (usbdev_t *dev)
{
	int i, timeout;

	dev->destroy = usb_msc_destroy;
	dev->poll = usb_msc_poll;

	configuration_descriptor_t *cd =
		(configuration_descriptor_t *) dev->configuration;
	interface_descriptor_t *interface =
		(interface_descriptor_t *) (((char *) cd) + cd->bLength);

	usb_debug ("  it uses %s command set\n",
		msc_subclass_strings[interface->bInterfaceSubClass]);
	usb_debug ("  it uses %s protocol\n",
		msc_protocol_strings[interface->bInterfaceProtocol]);


	if (interface->bInterfaceProtocol != 0x50) {
		printf ("  Protocol not supported.\n");
		return;
	}

	if ((interface->bInterfaceSubClass != 2) &&	// ATAPI 8020
		(interface->bInterfaceSubClass != 5) &&	// ATAPI 8070
		(interface->bInterfaceSubClass != 6)) {	// SCSI
		/* Other protocols, such as ATAPI don't seem to be very popular. looks like ATAPI would be really easy to add, if necessary. */
		printf ("  Interface SubClass not supported.\n");
		return;
	}

	dev->data = malloc (sizeof (usbmsc_inst_t));
	if (!dev->data)
		fatal("Not enough memory for USB MSC device.\n");

	MSC_INST (dev)->protocol = interface->bInterfaceSubClass;
	MSC_INST (dev)->bulk_in = 0;
	MSC_INST (dev)->bulk_out = 0;
	MSC_INST (dev)->cache = 0;

	for (i = 1; i <= dev->num_endp; i++) {
		if (dev->endpoints[i].endpoint == 0)
			continue;
		if (dev->endpoints[i].type != BULK)
			continue;
		if ((dev->endpoints[i].direction == IN)
		    && (MSC_INST (dev)->bulk_in == 0))
			MSC_INST (dev)->bulk_in = &dev->endpoints[i];
		if ((dev->endpoints[i].direction == OUT)
		    && (MSC_INST (dev)->bulk_out == 0))
			MSC_INST (dev)->bulk_out = &dev->endpoints[i];
	}

	if (MSC_INST (dev)->bulk_in == 0)
		fatal ("couldn't find bulk-in endpoint");
	if (MSC_INST (dev)->bulk_out == 0)
		fatal ("couldn't find bulk-out endpoint");
	usb_debug ("  using endpoint %x as in, %x as out\n",
		MSC_INST (dev)->bulk_in->endpoint,
		MSC_INST (dev)->bulk_out->endpoint);

	usb_debug ("  has %d luns\n", get_max_luns (dev) + 1);

	printf ("  Waiting for device to become ready...");
	timeout = 30 * 10; /* SCSI/ATA specs say we have to wait up to 30s. Ugh */
	while (test_unit_ready (dev) && --timeout) {
		mdelay (100);
		if (!(timeout % 10))
			printf (".");
	}
	if (test_unit_ready (dev)) {
		printf ("timeout. Device not ready. Still trying...\n");
	} else {
		printf ("ok.\n");
	}

	usb_debug ("  spin up");
	for (i = 0; i < 30; i++) {
		usb_debug (".");
		if (!spin_up (dev)) {
			usb_debug (" OK.");
			break;
		}
		mdelay (100);
	}
	usb_debug ("\n");

	read_capacity (dev);
	if (usbdisk_create)
		usbdisk_create (dev);
}
