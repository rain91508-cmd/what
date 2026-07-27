# Install script for directory: /home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp

# Set the install prefix
if(NOT DEFINED CMAKE_INSTALL_PREFIX)
  set(CMAKE_INSTALL_PREFIX "/home/cp/cross-tooling/capnp-host")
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

# Install shared libraries without execute permission?
if(NOT DEFINED CMAKE_INSTALL_SO_NO_EXE)
  set(CMAKE_INSTALL_SO_NO_EXE "1")
endif()

# Is this installation the result of a crosscompile?
if(NOT DEFINED CMAKE_CROSSCOMPILING)
  set(CMAKE_CROSSCOMPILING "FALSE")
endif()

# Set default install directory permissions.
if(NOT DEFINED CMAKE_OBJDUMP)
  set(CMAKE_OBJDUMP "/usr/bin/objdump")
endif()

if(CMAKE_INSTALL_COMPONENT STREQUAL "Unspecified" OR NOT CMAKE_INSTALL_COMPONENT)
  file(INSTALL DESTINATION "${CMAKE_INSTALL_PREFIX}/lib" TYPE STATIC_LIBRARY FILES "/home/cp/hwda/build-win/capnp-host/src/capnp/libcapnp.a")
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
  file(INSTALL DESTINATION "${CMAKE_INSTALL_PREFIX}/lib" TYPE STATIC_LIBRARY FILES "/home/cp/hwda/build-win/capnp-host/src/capnp/libcapnp-rpc.a")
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
  file(INSTALL DESTINATION "${CMAKE_INSTALL_PREFIX}/lib" TYPE STATIC_LIBRARY FILES "/home/cp/hwda/build-win/capnp-host/src/capnp/libcapnp-json.a")
endif()

if(CMAKE_INSTALL_COMPONENT STREQUAL "Unspecified" OR NOT CMAKE_INSTALL_COMPONENT)
  file(INSTALL DESTINATION "${CMAKE_INSTALL_PREFIX}/include/capnp/compat" TYPE FILE FILES
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/compat/json.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/compat/json.capnp.h"
    "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/compat/json.capnp"
    )
endif()

if(CMAKE_INSTALL_COMPONENT STREQUAL "Unspecified" OR NOT CMAKE_INSTALL_COMPONENT)
  file(INSTALL DESTINATION "${CMAKE_INSTALL_PREFIX}/lib" TYPE STATIC_LIBRARY FILES "/home/cp/hwda/build-win/capnp-host/src/capnp/libcapnp-websocket.a")
endif()

if(CMAKE_INSTALL_COMPONENT STREQUAL "Unspecified" OR NOT CMAKE_INSTALL_COMPONENT)
  file(INSTALL DESTINATION "${CMAKE_INSTALL_PREFIX}/include/capnp/compat" TYPE FILE FILES "/home/cp/hwda/third_party/Surelog/third_party/UHDM/third_party/capnproto/c++/src/capnp/compat/websocket-rpc.h")
endif()

if(CMAKE_INSTALL_COMPONENT STREQUAL "Unspecified" OR NOT CMAKE_INSTALL_COMPONENT)
  file(INSTALL DESTINATION "${CMAKE_INSTALL_PREFIX}/lib" TYPE STATIC_LIBRARY FILES "/home/cp/hwda/build-win/capnp-host/src/capnp/libcapnpc.a")
endif()

if(CMAKE_INSTALL_COMPONENT STREQUAL "Unspecified" OR NOT CMAKE_INSTALL_COMPONENT)
  if(EXISTS "$ENV{DESTDIR}${CMAKE_INSTALL_PREFIX}/bin/capnp" AND
     NOT IS_SYMLINK "$ENV{DESTDIR}${CMAKE_INSTALL_PREFIX}/bin/capnp")
    file(RPATH_CHECK
         FILE "$ENV{DESTDIR}${CMAKE_INSTALL_PREFIX}/bin/capnp"
         RPATH "")
  endif()
  file(INSTALL DESTINATION "${CMAKE_INSTALL_PREFIX}/bin" TYPE EXECUTABLE FILES "/home/cp/hwda/build-win/capnp-host/src/capnp/capnp")
  if(EXISTS "$ENV{DESTDIR}${CMAKE_INSTALL_PREFIX}/bin/capnp" AND
     NOT IS_SYMLINK "$ENV{DESTDIR}${CMAKE_INSTALL_PREFIX}/bin/capnp")
    if(CMAKE_INSTALL_DO_STRIP)
      execute_process(COMMAND "/usr/bin/strip" "$ENV{DESTDIR}${CMAKE_INSTALL_PREFIX}/bin/capnp")
    endif()
  endif()
endif()

if(CMAKE_INSTALL_COMPONENT STREQUAL "Unspecified" OR NOT CMAKE_INSTALL_COMPONENT)
  if(EXISTS "$ENV{DESTDIR}${CMAKE_INSTALL_PREFIX}/bin/capnpc-c++" AND
     NOT IS_SYMLINK "$ENV{DESTDIR}${CMAKE_INSTALL_PREFIX}/bin/capnpc-c++")
    file(RPATH_CHECK
         FILE "$ENV{DESTDIR}${CMAKE_INSTALL_PREFIX}/bin/capnpc-c++"
         RPATH "")
  endif()
  file(INSTALL DESTINATION "${CMAKE_INSTALL_PREFIX}/bin" TYPE EXECUTABLE FILES "/home/cp/hwda/build-win/capnp-host/src/capnp/capnpc-c++")
  if(EXISTS "$ENV{DESTDIR}${CMAKE_INSTALL_PREFIX}/bin/capnpc-c++" AND
     NOT IS_SYMLINK "$ENV{DESTDIR}${CMAKE_INSTALL_PREFIX}/bin/capnpc-c++")
    if(CMAKE_INSTALL_DO_STRIP)
      execute_process(COMMAND "/usr/bin/strip" "$ENV{DESTDIR}${CMAKE_INSTALL_PREFIX}/bin/capnpc-c++")
    endif()
  endif()
endif()

if(CMAKE_INSTALL_COMPONENT STREQUAL "Unspecified" OR NOT CMAKE_INSTALL_COMPONENT)
  if(EXISTS "$ENV{DESTDIR}${CMAKE_INSTALL_PREFIX}/bin/capnpc-capnp" AND
     NOT IS_SYMLINK "$ENV{DESTDIR}${CMAKE_INSTALL_PREFIX}/bin/capnpc-capnp")
    file(RPATH_CHECK
         FILE "$ENV{DESTDIR}${CMAKE_INSTALL_PREFIX}/bin/capnpc-capnp"
         RPATH "")
  endif()
  file(INSTALL DESTINATION "${CMAKE_INSTALL_PREFIX}/bin" TYPE EXECUTABLE FILES "/home/cp/hwda/build-win/capnp-host/src/capnp/capnpc-capnp")
  if(EXISTS "$ENV{DESTDIR}${CMAKE_INSTALL_PREFIX}/bin/capnpc-capnp" AND
     NOT IS_SYMLINK "$ENV{DESTDIR}${CMAKE_INSTALL_PREFIX}/bin/capnpc-capnp")
    if(CMAKE_INSTALL_DO_STRIP)
      execute_process(COMMAND "/usr/bin/strip" "$ENV{DESTDIR}${CMAKE_INSTALL_PREFIX}/bin/capnpc-capnp")
    endif()
  endif()
endif()

if(CMAKE_INSTALL_COMPONENT STREQUAL "Unspecified" OR NOT CMAKE_INSTALL_COMPONENT)
  execute_process(COMMAND "/usr/bin/cmake" -E create_symlink capnp "$ENV{DESTDIR}/home/cp/cross-tooling/capnp-host/bin/capnpc")
endif()

