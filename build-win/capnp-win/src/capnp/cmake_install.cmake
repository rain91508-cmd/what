# Install script for directory: /home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp

# Set the install prefix
if(NOT DEFINED CMAKE_INSTALL_PREFIX)
  set(CMAKE_INSTALL_PREFIX "/home/cp/cross-tooling/capnp-win")
endif()
string(REGEX REPLACE "/$" "" CMAKE_INSTALL_PREFIX "${CMAKE_INSTALL_PREFIX}")

# Set the install configuration name.
if(NOT DEFINED CMAKE_INSTALL_CONFIG_NAME)
  if(BUILD_TYPE)
    string(REGEX REPLACE "^[^A-Za-z0-9_]+" ""
           CMAKE_INSTALL_CONFIG_NAME "${BUILD_TYPE}")
  else()
    set(CMAKE_INSTALL_CONFIG_NAME "Release")
  endif()
  message(STATUS "Install configuration: \"${CMAKE_INSTALL_CONFIG_NAME}\"")
endif()

# Set the component getting installed.
if(NOT CMAKE_INSTALL_COMPONENT)
  if(COMPONENT)
    message(STATUS "Install component: \"${COMPONENT}\"")
    set(CMAKE_INSTALL_COMPONENT "${COMPONENT}")
  else()
    set(CMAKE_INSTALL_COMPONENT)
  endif()
endif()

# Is this installation the result of a crosscompile?
if(NOT DEFINED CMAKE_CROSSCOMPILING)
  set(CMAKE_CROSSCOMPILING "TRUE")
endif()

# Set default install directory permissions.
if(NOT DEFINED CMAKE_OBJDUMP)
  set(CMAKE_OBJDUMP "/usr/bin/x86_64-w64-mingw32-objdump")
endif()

if(CMAKE_INSTALL_COMPONENT STREQUAL "Unspecified" OR NOT CMAKE_INSTALL_COMPONENT)
  file(INSTALL DESTINATION "${CMAKE_INSTALL_PREFIX}/lib" TYPE STATIC_LIBRARY FILES "/home/cp/hwda/build-win/capnp-win/src/capnp/libcapnp.a")
endif()

if(CMAKE_INSTALL_COMPONENT STREQUAL "Unspecified" OR NOT CMAKE_INSTALL_COMPONENT)
  file(INSTALL DESTINATION "${CMAKE_INSTALL_PREFIX}/include/capnp" TYPE FILE FILES
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/c++.capnp.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/common.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/blob.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/endian.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/layout.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/orphan.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/list.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/any.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/message.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/capability.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/membrane.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/dynamic.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/schema.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/schema.capnp.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/stream.capnp.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/schema-lite.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/schema-loader.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/schema-parser.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/pretty-print.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/serialize.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/serialize-async.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/serialize-packed.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/serialize-text.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/pointer-helpers.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/generated-header-support.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/raw-schema.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/c++.capnp"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/schema.capnp"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/stream.capnp"
    )
endif()

if(CMAKE_INSTALL_COMPONENT STREQUAL "Unspecified" OR NOT CMAKE_INSTALL_COMPONENT)
  file(INSTALL DESTINATION "${CMAKE_INSTALL_PREFIX}/include/capnp/compat" TYPE FILE FILES "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/compat/std-iterator.h")
endif()

if(CMAKE_INSTALL_COMPONENT STREQUAL "Unspecified" OR NOT CMAKE_INSTALL_COMPONENT)
  file(INSTALL DESTINATION "${CMAKE_INSTALL_PREFIX}/lib" TYPE STATIC_LIBRARY FILES "/home/cp/hwda/build-win/capnp-win/src/capnp/libcapnp-rpc.a")
endif()

if(CMAKE_INSTALL_COMPONENT STREQUAL "Unspecified" OR NOT CMAKE_INSTALL_COMPONENT)
  file(INSTALL DESTINATION "${CMAKE_INSTALL_PREFIX}/include/capnp" TYPE FILE FILES
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/rpc-prelude.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/rpc.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/rpc-twoparty.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/rpc.capnp.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/rpc-twoparty.capnp.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/persistent.capnp.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/ez-rpc.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/rpc.capnp"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/rpc-twoparty.capnp"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/persistent.capnp"
    )
endif()

if(CMAKE_INSTALL_COMPONENT STREQUAL "Unspecified" OR NOT CMAKE_INSTALL_COMPONENT)
  file(INSTALL DESTINATION "${CMAKE_INSTALL_PREFIX}/lib" TYPE STATIC_LIBRARY FILES "/home/cp/hwda/build-win/capnp-win/src/capnp/libcapnp-json.a")
endif()

if(CMAKE_INSTALL_COMPONENT STREQUAL "Unspecified" OR NOT CMAKE_INSTALL_COMPONENT)
  file(INSTALL DESTINATION "${CMAKE_INSTALL_PREFIX}/include/capnp/compat" TYPE FILE FILES
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/compat/json.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/compat/json.capnp.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/compat/json.capnp"
    )
endif()

if(CMAKE_INSTALL_COMPONENT STREQUAL "Unspecified" OR NOT CMAKE_INSTALL_COMPONENT)
  file(INSTALL DESTINATION "${CMAKE_INSTALL_PREFIX}/lib" TYPE STATIC_LIBRARY FILES "/home/cp/hwda/build-win/capnp-win/src/capnp/libcapnp-websocket.a")
endif()

if(CMAKE_INSTALL_COMPONENT STREQUAL "Unspecified" OR NOT CMAKE_INSTALL_COMPONENT)
  file(INSTALL DESTINATION "${CMAKE_INSTALL_PREFIX}/include/capnp/compat" TYPE FILE FILES "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/compat/websocket-rpc.h")
endif()

if(CMAKE_INSTALL_COMPONENT STREQUAL "Unspecified" OR NOT CMAKE_INSTALL_COMPONENT)
  file(INSTALL DESTINATION "${CMAKE_INSTALL_PREFIX}/lib" TYPE STATIC_LIBRARY FILES "/home/cp/hwda/build-win/capnp-win/src/capnp/libcapnpc.a")
endif()

if(CMAKE_INSTALL_COMPONENT STREQUAL "Unspecified" OR NOT CMAKE_INSTALL_COMPONENT)
  file(INSTALL DESTINATION "${CMAKE_INSTALL_PREFIX}/bin" TYPE EXECUTABLE FILES "/home/cp/hwda/build-win/capnp-win/src/capnp/capnp.exe")
  if(EXISTS "$ENV{DESTDIR}${CMAKE_INSTALL_PREFIX}/bin/capnp.exe" AND
     NOT IS_SYMLINK "$ENV{DESTDIR}${CMAKE_INSTALL_PREFIX}/bin/capnp.exe")
    if(CMAKE_INSTALL_DO_STRIP)
      execute_process(COMMAND "/usr/bin/x86_64-w64-mingw32-strip" "$ENV{DESTDIR}${CMAKE_INSTALL_PREFIX}/bin/capnp.exe")
    endif()
  endif()
endif()

if(CMAKE_INSTALL_COMPONENT STREQUAL "Unspecified" OR NOT CMAKE_INSTALL_COMPONENT)
  file(INSTALL DESTINATION "${CMAKE_INSTALL_PREFIX}/bin" TYPE EXECUTABLE FILES "/home/cp/hwda/build-win/capnp-win/src/capnp/capnpc-c++.exe")
  if(EXISTS "$ENV{DESTDIR}${CMAKE_INSTALL_PREFIX}/bin/capnpc-c++.exe" AND
     NOT IS_SYMLINK "$ENV{DESTDIR}${CMAKE_INSTALL_PREFIX}/bin/capnpc-c++.exe")
    if(CMAKE_INSTALL_DO_STRIP)
      execute_process(COMMAND "/usr/bin/x86_64-w64-mingw32-strip" "$ENV{DESTDIR}${CMAKE_INSTALL_PREFIX}/bin/capnpc-c++.exe")
    endif()
  endif()
endif()

if(CMAKE_INSTALL_COMPONENT STREQUAL "Unspecified" OR NOT CMAKE_INSTALL_COMPONENT)
  file(INSTALL DESTINATION "${CMAKE_INSTALL_PREFIX}/bin" TYPE EXECUTABLE FILES "/home/cp/hwda/build-win/capnp-win/src/capnp/capnpc-capnp.exe")
  if(EXISTS "$ENV{DESTDIR}${CMAKE_INSTALL_PREFIX}/bin/capnpc-capnp.exe" AND
     NOT IS_SYMLINK "$ENV{DESTDIR}${CMAKE_INSTALL_PREFIX}/bin/capnpc-capnp.exe")
    if(CMAKE_INSTALL_DO_STRIP)
      execute_process(COMMAND "/usr/bin/x86_64-w64-mingw32-strip" "$ENV{DESTDIR}${CMAKE_INSTALL_PREFIX}/bin/capnpc-capnp.exe")
    endif()
  endif()
endif()

if(CMAKE_INSTALL_COMPONENT STREQUAL "Unspecified" OR NOT CMAKE_INSTALL_COMPONENT)
  execute_process(COMMAND "/usr/bin/cmake" -E copy "$ENV{DESTDIR}/home/cp/cross-tooling/capnp-win/bin/capnp.exe" "$ENV{DESTDIR}/home/cp/cross-tooling/capnp-win/bin/capnpc.exe")
endif()

