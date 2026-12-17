"""Conservative native Cargo classification and workspace resolution.

No aliases or plugin commands are executed to discover their behavior. This is
the dispatcher's parser, not a substitute for effective-config qualification.
"""

from __future__ import annotations

from dataclasses import dataclass
import json
import os
import re
from pathlib import Path
import subprocess

from .state import BoundaryError


WORKSPACE_COMMANDS = frozenset({"build", "check", "test", "bench", "doc", "run", "metadata", "fetch", "clean"})
QUALITY_COMPONENTS = {"fmt": ("cargo-fmt", "rustfmt", "rustc"),
                      "clippy": ("cargo-clippy", "clippy-driver", "rustc")}
READ_ONLY_COMMANDS = frozenset({"version", "help", "locate-project"})
BUILTIN_ALIASES = {"b": "build", "c": "check", "d": "doc", "r": "run", "t": "test"}
FORBIDDEN_FLAGS = frozenset({"--target-dir", "--build-dir", "--artifact-dir", "--out-dir", "--config", "--lockfile-path"})


@dataclass(frozen=True)
class Invocation:
    arguments: tuple[str, ...]
    toolchain: str | None
    command: str
    manifest: str | None
    mode: str
    command_index: int = 0


def classify(arguments: list[str]) -> Invocation:
    tokens = list(arguments)
    toolchain = None
    if tokens and tokens[0].startswith("+"):
        toolchain = tokens.pop(0)
        if len(toolchain) == 1:
            raise BoundaryError("invalid-toolchain-selector")
    command = None
    version = False
    help_requested = False
    while tokens:
        token = tokens.pop(0)
        if token in {"-V", "--version"}:
            version = True
        elif token in {"-h", "--help"}:
            help_requested = True
        elif token in {"-q", "--quiet", "--verbose", "--locked", "--offline", "--frozen"}:
            continue
        elif token.startswith("-") and set(token[1:]) == {"v"}:
            continue
        elif token == "--color":
            if not tokens or tokens.pop(0) not in {"auto", "always", "never"}:
                raise BoundaryError("invalid-global-argument")
        elif token.startswith("--color=") and token.split("=", 1)[1] in {"auto", "always", "never"}:
            continue
        elif token.startswith("-"):
            raise BoundaryError("unsupported-global-argument")
        else:
            command = BUILTIN_ALIASES.get(token, token)
            break
    if command is None:
        if version or help_requested or not arguments:
            return Invocation(tuple(arguments), toolchain, "version" if version else "help", None, "read-only")
        raise BoundaryError("cargo-command-required")
    command_index = len(arguments) - len(tokens) - 1
    if command not in WORKSPACE_COMMANDS | READ_ONLY_COMMANDS | QUALITY_COMPONENTS.keys():
        raise BoundaryError("cargo-command-not-qualified")
    if command == "help" and len(tokens) == 1 and tokens[0] in QUALITY_COMPONENTS:
        return classify(([toolchain] if toolchain else []) + [tokens[0], "--help"])
    if command == "help":
        subjects = [token for token in tokens if not token.startswith("-")]
        if len(subjects) > 1 or any(
            BUILTIN_ALIASES.get(subject, subject) not in WORKSPACE_COMMANDS | READ_ONLY_COMMANDS
            for subject in subjects
        ):
            raise BoundaryError("cargo-help-plugin-not-qualified")
    manifest = None
    index = 0
    while index < len(tokens):
        token = tokens[index]
        if token == "--":
            if command == "clippy":
                validate_lint_arguments(tokens[index + 1:])
                break
            if command not in {"run", "test", "bench"}:
                raise BoundaryError("unsupported-argument-separator")
            break
        flag = token.split("=", 1)[0]
        if flag in FORBIDDEN_FLAGS or token.startswith(("-Z", "-C")):
            raise BoundaryError("cargo-output-or-config-override")
        if flag == "--manifest-path":
            if manifest is not None:
                raise BoundaryError("duplicate-manifest-path")
            if "=" in token:
                manifest = token.split("=", 1)[1]
            else:
                index += 1
                manifest = tokens[index] if index < len(tokens) else ""
            if not manifest or manifest.startswith("-"):
                raise BoundaryError("invalid-manifest-path")
        index += 1
    informational = command in QUALITY_COMPONENTS and any(token in {"-h", "--help", "-V", "--version"} for token in tokens)
    mode = "read-only" if command in READ_ONLY_COMMANDS or informational else "exclusive" if command == "clean" else "task"
    return Invocation(tuple(arguments), toolchain, command, manifest, mode, command_index)


def validate_lint_arguments(tokens: list[str]) -> None:
    """Clippy may change lint levels, never pass output/codegen flags to rustc."""
    index = 0
    levels = {"-A", "-W", "-D", "-F", "--allow", "--warn", "--deny", "--forbid", "--force-warn", "--cap-lints"}
    while index < len(tokens):
        token = tokens[index]
        if token in levels:
            index += 1
            value = tokens[index] if index < len(tokens) else ""
        elif token.split("=", 1)[0] in levels and "=" in token:
            value = token.split("=", 1)[1]
        elif token[:2] in {"-A", "-W", "-D", "-F"}:
            value = token[2:]
        else:
            raise BoundaryError("clippy-compiler-argument-not-qualified")
        if not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_:-]*", value):
            raise BoundaryError("clippy-compiler-argument-not-qualified")
        index += 1


def resolve_workspace(native_cargo: Path, invocation: Invocation, *, cwd: Path, env: dict[str, str]) -> Path:
    if not native_cargo.is_absolute() or not cwd.is_absolute():
        raise BoundaryError("absolute-native-cargo-and-cwd-required")
    arguments = [str(native_cargo)]
    if invocation.toolchain:
        arguments.append(invocation.toolchain)
    arguments += ["locate-project", "--workspace", "--message-format", "json"]
    if invocation.manifest is not None:
        arguments += ["--manifest-path", invocation.manifest]
    try:
        result = subprocess.run(arguments, cwd=cwd, env=env, capture_output=True,
                                text=True, timeout=15, check=False)
        if result.returncode != 0:
            raise BoundaryError("workspace-resolution-failed")
        value = json.loads(result.stdout)
        root = value.get("root") if isinstance(value, dict) else None
        if not isinstance(root, str) or not os.path.isabs(root):
            raise BoundaryError("workspace-resolution-invalid")
        manifest = Path(root).resolve(strict=True)
        if manifest.name != "Cargo.toml" or not manifest.is_file():
            raise BoundaryError("workspace-resolution-invalid")
        return manifest.parent
    except (OSError, ValueError, subprocess.SubprocessError) as exc:
        # Native stderr may contain caller config values. Do not expose it here.
        raise BoundaryError("workspace-resolution-failed") from exc
