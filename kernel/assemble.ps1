# SPDX-FileCopyrightText: 2020 Sean Cross <sean@xobs.io>
# SPDX-FileCopyrightText: 2023 Foundation Devices, Inc <hello@foundationdevices.com>
# SPDX-License-Identifier: Apache-2.0

# RISC-V startup is assembled by rustc through global_asm!. Only ARM still
# regenerates a prebuilt archive with this script.
$crate = "xous-kernel"

New-Item -Force -Path bin -Type Directory | Out-Null
Remove-Item -Force bin/arm*.a

arm-none-eabi-gcc -ggdb3 -c -march=armv7-a src/arch/arm/asm.S -o bin/$crate.o
ar crs bin/armv7a-unknown-xous-elf.a bin/$crate.o

Remove-Item bin/$crate.o
