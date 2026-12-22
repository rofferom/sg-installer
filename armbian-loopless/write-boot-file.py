from pathlib import Path
import math
import re
import subprocess
import sys
import tempfile

fs, source, image_path, work = map(Path, sys.argv[1:])

def debugfs(command):
    return subprocess.check_output(['debugfs', '-R', command, fs], stderr=subprocess.DEVNULL,
                                   text=True)

block_size = int(re.search(r'^Block size:\s*(\d+)', debugfs('stats'), re.M)[1])
size = source.stat().st_size
with tempfile.TemporaryDirectory(dir=work) as temporary:
    dense = Path(temporary) / 'boot-file'
    dense.write_bytes(source.read_bytes().replace(b'\x00', b'\xff'))
    commands = f'rm {image_path}\nwrite {dense} {image_path}\nsif {image_path} mode 0100644\n'
    subprocess.run(['debugfs', '-w', '-f', '/dev/stdin', fs], input=commands, text=True, check=True)

extents = debugfs(f'dump_extents -l {image_path}')
expected_block = 0
with source.open('rb') as original, fs.open('r+b') as image:
    for extent in extents.splitlines()[1:]:
        numbers = list(map(int, re.findall(r'\d+', extent)))
        assert len(numbers) == 9, extent
        depth, max_depth, _, _, first, last, start, end, length = numbers
        assert depth == max_depth == 0, extents
        assert first == expected_block and last - first + 1 == end - start + 1 == length, extents
        image.seek(start * block_size)
        image.write(original.read(length * block_size))
        expected_block += length
    assert expected_block == math.ceil(size / block_size) and not original.read(1), extents

with tempfile.TemporaryDirectory(dir=work) as temporary:
    recovered = Path(temporary) / 'readback'
    debugfs(f'dump {image_path} {recovered}')
    subprocess.run(['cmp', source, recovered], check=True)
