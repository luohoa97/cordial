#!/bin/sh
# Makes the layers and their numbers in out/ again, and checks them. About a minute on 6 threads.
# Needs Blender 5, and Python with NumPy and Pillow.
cd "$(dirname "$0")" || exit 1
mkdir -p work/raw
nice -n 19 blender -b -t 6 --factory-startup --python-exit-code 1 -P sleigh.py -- "$PWD/work/raw" >work/log 2>&1 || { tail -25 work/log; exit 1; }
python3 pack.py work/raw out
