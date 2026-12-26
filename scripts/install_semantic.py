"""Install the optional local model. Requires only Python 3.9+."""
import hashlib
import os
from pathlib import Path
import tempfile
import urllib.request

MODEL = "potion-multilingual-128M"
REVISION = "73908c3438cf03b6a01bcb9611d62b23d0726f08"
FILES = {
    "tokenizer.json": "19f1909063da3cfe3bd83a782381f040dccea475f4816de11116444a73e1b6a1",
    "model.safetensors": "14b5eb39cb4ce5666da8ad1f3dc6be4346e9b2d601c073302fa0a31bf7943397",
}


def directory():
    override = os.getenv("AIMEM_MODEL_DIR")
    if override is not None:
        if override in ("", "off"):
            raise SystemExit("Unset AIMEM_MODEL_DIR to enable model installation.")
        return Path(override)
    if os.getenv("AIMEM_DATA_DIR"):
        base = Path(os.environ["AIMEM_DATA_DIR"])
    elif os.name == "nt":
        base = Path(os.environ["LOCALAPPDATA"]) / "ai-memory"
    elif os.getenv("XDG_DATA_HOME"):
        base = Path(os.environ["XDG_DATA_HOME"]) / "ai-memory"
    else:
        base = Path.home() / ".ai-memory"
    return base / "models" / MODEL


def digest(path):
    checksum = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            checksum.update(chunk)
    return checksum.hexdigest()


def install():
    root = directory()
    root.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=root) as temp:
        for name, expected in FILES.items():
            dest = root / name
            if dest.is_file() and digest(dest) == expected:
                print("Verified", dest)
                continue
            url = f"https://huggingface.co/minishlab/{MODEL}/resolve/{REVISION}/{name}"
            partial = Path(temp) / name
            with urllib.request.urlopen(url, timeout=120) as source, partial.open("wb") as target:
                for chunk in iter(lambda: source.read(1024 * 1024), b""):
                    target.write(chunk)
            if digest(partial) != expected:
                raise SystemExit(f"Checksum mismatch for {name}")
            partial.replace(dest)
            print("Installed", dest)


if __name__ == "__main__":
    install()
