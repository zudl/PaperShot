#!/bin/bash
# First process of the virtual machine: what docker gives a container, then desk.sh. /out/command: seconds, desktop, command.
export PATH=/usr/sbin:/usr/bin:/sbin:/bin
mount -t proc proc /proc; mount -t sysfs sys /sys; mount -t tmpfs run /run; mount -t tmpfs tmp /tmp
mkdir -p /dev/pts /dev/shm; mount -t devpts pts /dev/pts; mount -t tmpfs shm /dev/shm; chmod 1777 /tmp /dev/shm
mount -t cgroup2 cgroup /sys/fs/cgroup
# There is no `ip`: SIOCSIFFLAGS, IFF_UP.
python3 -c 'import fcntl, socket, struct; fcntl.ioctl(socket.socket(), 0x8914, struct.pack("16sh14x", b"lo", 1))'
echo "127.0.0.1 localhost" >/etc/hosts
modprobe vgem; modprobe uinput
chmod 666 /dev/udmabuf /dev/uinput
mapfile -t command </out/command
timeout -k 5 "${command[0]}" /bed/desk.sh "${command[@]:1}"
echo $? >/out/status
sync; echo o >/proc/sysrq-trigger; sleep 5
