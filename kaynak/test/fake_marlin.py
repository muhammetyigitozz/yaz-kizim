"""Sahte Marlin: pty üzerinden 'ok' akışı, checksum kontrolü, rastgele Resend."""
import os, pty, random, sys, time, re

random.seed(1)
master, slave = pty.openpty()
import tty
tty.setraw(slave)
name = os.ttyname(slave)
open(sys.argv[1], "w").write(name)
acc = open(sys.argv[2], "w")
expected = 1
buf = b""
resends = 0
sd = [0]

def out(s):
    os.write(master, (s + "\n").encode())

out("start")
out("echo:Marlin 2.0.8 sahte")

def checksum(s):
    c = 0
    for b in s.encode():
        c ^= b
    return c

def reply(cmd):
    if cmd.startswith("M115"):
        out("FIRMWARE_NAME:Marlin SAHTE SOURCE_CODE_URL:x")
    elif cmd.startswith("M851"):
        out("echo:  M851 X-31.80 Y-40.50 Z-2.10 ; (mm)")
    elif cmd.startswith("G30"):
        x = float(re.search(r"X(-?[\d.]+)", cmd).group(1))
        y = float(re.search(r"Y(-?[\d.]+)", cmd).group(1))
        z = 0.002 * x - 0.001 * y + 0.1
        out(f"Bed X: {x:.2f} Y: {y:.2f} Z: {z:.3f}")
    elif cmd.startswith("M420 V"):
        out("Bilinear Leveling Grid:")
        out("      0      1      2      3")
        for j in range(4):
            out(f" {j} " + " ".join(f"{0.01*j - 0.02*i:+.3f}" for i in range(4)))
    elif cmd.startswith("G28"):
        for _ in range(2):
            out("echo:busy: processing")
            time.sleep(0.3)
    elif cmd.startswith("M105"):
        os.write(master, b"ok T:200.0 /200.0 B:60.0 /60.0 @:0 B@:0\n")
        return False
    elif cmd.startswith("M27 C"):
        out("Current file: TEST.GCO TEST.gcode")
    elif cmd.startswith("M27"):
        sd[0] += 245
        if sd[0] <= 980:
            out(f"SD printing byte {sd[0]}/1000")
        else:
            out("Not SD printing")
    elif cmd.startswith("M28"):
        out("Writing to file: " + cmd.split()[1])
    elif cmd.startswith("M29"):
        out("Done saving file.")
    return True

while True:
    try:
        data = os.read(master, 4096)
    except OSError:
        break
    if not data:
        break
    buf += data
    while b"\n" in buf:
        line, buf = buf.split(b"\n", 1)
        line = line.decode().strip()
        if not line:
            continue
        if not line.startswith("N"):
            if line.startswith("M110"):
                expected = 1
            acc.write("RAW " + line + "\n"); acc.flush()
            out("ok")
            continue
        m = re.match(r"N(\d+) (.*)\*(\d+)$", line)
        body = line[: line.rfind("*")]
        n, cmd, cs = int(m.group(1)), m.group(2), int(m.group(3))
        bad = checksum(body) != cs or n != expected
        # rastgele bozulma: iş satırlarının %4'ünde
        if not bad and cmd.startswith("G1 X") and random.random() < 0.04:
            bad = True
        if bad:
            resends += 1
            out(f"Error:checksum mismatch, Last Line: {expected-1}")
            out(f"Resend: {expected}")
            out("ok")
            continue
        expected += 1
        acc.write(cmd + "\n"); acc.flush()
        if reply(cmd):
            out("ok")
