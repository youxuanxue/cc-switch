"""Minimal in-process access to the macOS login Keychain."""

from __future__ import annotations

import ctypes
import sys


ERR_SEC_ITEM_NOT_FOUND = -25300


class KeychainError(RuntimeError):
    pass


class _SecurityFramework:
    def __init__(self) -> None:
        if sys.platform != "darwin":
            raise KeychainError("macOS Security.framework is unavailable")
        security = ctypes.CDLL(
            "/System/Library/Frameworks/Security.framework/Security"
        )
        self.find = security.SecKeychainFindGenericPassword
        self.find.argtypes = [
            ctypes.c_void_p,
            ctypes.c_uint32,
            ctypes.c_void_p,
            ctypes.c_uint32,
            ctypes.c_void_p,
            ctypes.POINTER(ctypes.c_uint32),
            ctypes.POINTER(ctypes.c_void_p),
            ctypes.POINTER(ctypes.c_void_p),
        ]
        self.find.restype = ctypes.c_int32
        self.add = security.SecKeychainAddGenericPassword
        self.add.argtypes = [
            ctypes.c_void_p,
            ctypes.c_uint32,
            ctypes.c_void_p,
            ctypes.c_uint32,
            ctypes.c_void_p,
            ctypes.c_uint32,
            ctypes.c_void_p,
            ctypes.c_void_p,
        ]
        self.add.restype = ctypes.c_int32
        self.free = security.SecKeychainItemFreeContent
        self.free.argtypes = [ctypes.c_void_p, ctypes.c_void_p]
        self.free.restype = ctypes.c_int32


def _framework() -> _SecurityFramework:
    return _SecurityFramework()


def _input_buffer(value: str) -> tuple[bytes, ctypes.Array]:
    encoded = value.encode("utf-8", errors="strict")
    return encoded, ctypes.create_string_buffer(encoded)


def read_generic_password(*, account: str, service: str) -> str | None:
    api = _framework()
    account_bytes, account_buffer = _input_buffer(account)
    service_bytes, service_buffer = _input_buffer(service)
    password_length = ctypes.c_uint32()
    password_data = ctypes.c_void_p()
    status = api.find(
        None,
        len(service_bytes),
        ctypes.cast(service_buffer, ctypes.c_void_p),
        len(account_bytes),
        ctypes.cast(account_buffer, ctypes.c_void_p),
        ctypes.byref(password_length),
        ctypes.byref(password_data),
        None,
    )
    if status == ERR_SEC_ITEM_NOT_FOUND:
        return None
    if status != 0:
        raise KeychainError(f"Keychain read failed with OSStatus {status}")
    try:
        raw = ctypes.string_at(password_data, password_length.value)
        return raw.decode("utf-8", errors="strict")
    finally:
        if password_data.value:
            api.free(None, password_data)


def add_generic_password(*, account: str, service: str, password: str) -> None:
    api = _framework()
    account_bytes, account_buffer = _input_buffer(account)
    service_bytes, service_buffer = _input_buffer(service)
    password_bytes, password_buffer = _input_buffer(password)
    try:
        status = api.add(
            None,
            len(service_bytes),
            ctypes.cast(service_buffer, ctypes.c_void_p),
            len(account_bytes),
            ctypes.cast(account_buffer, ctypes.c_void_p),
            len(password_bytes),
            ctypes.cast(password_buffer, ctypes.c_void_p),
            None,
        )
    finally:
        ctypes.memset(password_buffer, 0, len(password_buffer))
    if status != 0:
        raise KeychainError(f"Keychain write failed with OSStatus {status}")
