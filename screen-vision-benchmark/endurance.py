"""Run the embedding-observer endurance workload."""
from pathlib import Path
import subprocess
import sys

if __name__ == '__main__':
    subprocess.run([sys.executable, str(Path(__file__).with_name('embedding-endurance.py')), *sys.argv[1:]], check=True)
