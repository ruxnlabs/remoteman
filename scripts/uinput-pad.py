#!/usr/bin/env python3
"""A virtual game controller for tests, made through /dev/uinput: "remoteman test pad", laid
out as the kernel shows an Xbox pad (the left stick on X/Y, the right on RX/RY, triggers on
Z/RZ, the D-pad as a hat). It is a real input device for as long as this runs, on the whole
computer, so keep it for seconds; it is removed when this ends, however it ends.

    uinput-pad.py [name=...] STEP...

Steps, done in order:
    wait=SECONDS
    down=BUTTON  up=BUTTON     a b x y lb rb back start guide ls rs
    lx=N ly=N rx=N ry=N        a stick's axis as the device has it: -32768 to 32767, down and right positive
    lt=N rt=N                  a trigger, 0 to 255
    hat=X,Y                    the D-pad: -1, 0 or 1 each, left and up negative
"""
import fcntl, os, struct, sys, time

EV_SYN, EV_KEY, EV_ABS = 0, 1, 3
# X is the west button and Y the north one; an Xbox pad's driver sends them as BTN_NORTH (0x133)
# and BTN_WEST (0x134), by their letters.
KEYS = {"a": 0x130, "b": 0x131, "x": 0x133, "y": 0x134, "lb": 0x136, "rb": 0x137, "back": 0x13a, "start": 0x13b, "guide": 0x13c, "ls": 0x13d, "rs": 0x13e}
AXES = {"lx": (0x00, -32768, 32767), "ly": (0x01, -32768, 32767), "lt": (0x02, 0, 255), "rx": (0x03, -32768, 32767), "ry": (0x04, -32768, 32767), "rt": (0x05, 0, 255), "hatx": (0x10, -1, 1), "haty": (0x11, -1, 1)}

def request(direction, nr, size):
    return (direction << 30) | (size << 16) | (ord("U") << 8) | nr

UI_DEV_CREATE, UI_DEV_DESTROY = request(0, 1, 0), request(0, 2, 0)
UI_DEV_SETUP, UI_ABS_SETUP = request(1, 3, 92), request(1, 4, 28)
UI_SET_EVBIT, UI_SET_KEYBIT, UI_SET_ABSBIT = request(1, 100, 4), request(1, 101, 4), request(1, 103, 4)

def main():
    steps = sys.argv[1:]
    name = "remoteman test pad"
    if steps and steps[0].startswith("name="):
        name = steps.pop(0)[5:]
    fd = os.open("/dev/uinput", os.O_WRONLY | os.O_NONBLOCK)

    def emit(kind, code, value):
        os.write(fd, struct.pack("llHHi", 0, 0, kind, code, value))

    def report():
        emit(EV_SYN, 0, 0)

    fcntl.ioctl(fd, UI_SET_EVBIT, EV_KEY)
    fcntl.ioctl(fd, UI_SET_EVBIT, EV_ABS)
    for code in KEYS.values():
        fcntl.ioctl(fd, UI_SET_KEYBIT, code)
    for code, low, high in AXES.values():
        fcntl.ioctl(fd, UI_SET_ABSBIT, code)
        # struct uinput_abs_setup: the code, then value, minimum, maximum, fuzz, flat, resolution.
        fcntl.ioctl(fd, UI_ABS_SETUP, struct.pack("HHiiiiii", code, 0, 0, low, high, 0, 0, 0))
    # struct uinput_setup: bus (6: virtual), vendor, product, version; the name; no force feedback.
    fcntl.ioctl(fd, UI_DEV_SETUP, struct.pack("HHHH80sI", 6, 0, 0, 1, name.encode(), 0))
    fcntl.ioctl(fd, UI_DEV_CREATE)
    print("made:", name, flush=True)
    try:
        for step in steps:
            what, _, value = step.partition("=")
            if what == "wait":
                time.sleep(float(value))
                continue
            if what in ("down", "up"):
                emit(EV_KEY, KEYS[value], 1 if what == "down" else 0)
            elif what == "hat":
                x, y = value.split(",")
                emit(EV_ABS, AXES["hatx"][0], int(x))
                emit(EV_ABS, AXES["haty"][0], int(y))
            elif what in AXES:
                emit(EV_ABS, AXES[what][0], int(value))
            else:
                sys.exit("unknown step: " + step)
            report()
            print(step, flush=True)
    finally:
        fcntl.ioctl(fd, UI_DEV_DESTROY)
        os.close(fd)
        print("removed:", name, flush=True)

main()
