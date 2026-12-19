// SPDX-License-Identifier: Apache-2.0
// Idle JTAG DPI implementation for offline native Debug regressions.
extern "C" int jtag_tick(unsigned char* jtag_TCK,
                         unsigned char* jtag_TMS,
                         unsigned char* jtag_TDI,
                         unsigned char* jtag_TRSTn,
                         unsigned char* sysrstn,
                         unsigned char /*jtag_TDO*/) {
  *jtag_TCK = 1;
  *jtag_TMS = 1;
  *jtag_TDI = 0;
  *jtag_TRSTn = 1;
  *sysrstn = 1;
  return 0;
}
