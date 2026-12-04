"""Include Rust dependency license information and notices with a binary archive."""

import json
import shutil
import subprocess
import sys
from pathlib import Path


def main(output: Path) -> None:
    manifests = (Path("Cargo.toml"), Path("spikes/inference/Cargo.toml"))
    packages = {}
    for manifest in manifests:
        metadata = json.loads(
            subprocess.check_output(
                ["cargo", "metadata", "--locked", "--format-version", "1",
                 "--filter-platform", "x86_64-unknown-linux-gnu",
                 "--manifest-path", str(manifest)],
                text=True,
            )
        )
        resolved = {node["id"] for node in metadata["resolve"]["nodes"]}
        for package in metadata["packages"]:
            if package["id"] in resolved and package["source"]:
                packages[package["id"]] = package

    lines = [
        "Rust dependency notices",
        "",
        "This inventory includes resolved build dependencies. Models are downloaded separately.",
        "The source of the Tapes project is available at the corresponding GitHub release tag.",
        "",
    ]
    for package in sorted(packages.values(), key=lambda p: (p["name"], p["version"])):
        name, version = package["name"], package["version"]
        lines.append(f"{name} {version} — {package['license'] or 'see bundled license text'}")
        lines.append(f"  https://crates.io/crates/{name}/{version}")
        directory = Path(package["manifest_path"]).parent
        files = {
            entry.resolve() for entry in directory.iterdir()
            if entry.is_file()
            and entry.name.upper().startswith(("LICENSE", "LICENCE", "COPYING", "NOTICE", "COPYRIGHT", "UNLICENSE"))
        }
        if package["license_file"]:
            files.add((directory / package["license_file"]).resolve())
        if files:
            target = output / "licenses" / f"{name}-{version}"
            target.mkdir(parents=True, exist_ok=True)
            for path in sorted(files):
                shutil.copyfile(path, target / path.name)
    (output / "THIRD-PARTY-NOTICES.txt").write_text("\n".join(lines) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main(Path(sys.argv[1]))
