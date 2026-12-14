# DAC correction factors 0.7 through 1.5. No floating point in win32k.
print("static const BYTE ramp[9][256] = {")
for factor in range(7, 16):
    print("    {" + ",".join(str(round(255 * (i / 255)**(10 / factor))) for i in range(256)) + "},")
print("};")
