PawnIO modules
==============

LpcIO.bin, IntelMSR.bin, AMDFamily10.bin and AMDFamily17.bin are signed modules for the PawnIO driver, unmodified. The
helper contains them and hands them to the driver, which runs only modules signed by its author.

Copyright (C) 2023-2025 namazso. GNU Lesser General Public License, version 2.1 or later: see LGPL-2.1.txt.
Source: https://github.com/namazso/PawnIO.Modules (LpcIO.p, IntelMSR.p, AMDFamily10.p, AMDFamily17.p)

They were taken from LibreHardwareMonitorLib 0.9.6 with tools\extract-modules.ps1, which also writes SHA256SUMS.
