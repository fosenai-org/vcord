"""One portable archive format for reviewed release and delivery trees."""
import argparse
import gzip
import os
from pathlib import Path
import stat
import tarfile


def create(root, output):
    root, output = Path(root), Path(output)
    if root.is_symlink() or not root.is_dir() or output.resolve().is_relative_to(root.resolve()):
        raise ValueError("archive requires a regular source and external new output")
    paths = [root]
    for parent, dirs, files in os.walk(root, followlinks=False):
        paths.extend(Path(parent) / name for name in dirs + files)
    with output.open("xb") as dest, gzip.GzipFile(filename="", mode="wb", fileobj=dest, mtime=0) as zipped:
        with tarfile.open(fileobj=zipped, mode="w", format=tarfile.PAX_FORMAT, dereference=False) as stream:
            for path in sorted(paths):
                mode = path.lstat().st_mode
                if not (stat.S_ISREG(mode) or stat.S_ISDIR(mode) or stat.S_ISLNK(mode)) or mode & 0o7000:
                    raise ValueError("unsupported archive entry: " + str(path))
                info = stream.gettarinfo(str(path), str(path.relative_to(root.parent)))
                info.uid = info.gid = info.mtime = 0
                info.uname = info.gname = ""
                info.pax_headers = {}
                if info.isfile():
                    with path.open("rb") as source:
                        stream.addfile(info, source)
                else:
                    stream.addfile(info)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    create(args.root, args.output)
