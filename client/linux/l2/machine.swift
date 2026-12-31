// machine <vmlinux> <disk> <repository> <out directory>: a Linux machine without a window until it powers off.
import Foundation
import Virtualization

let args = CommandLine.arguments
let configuration = VZVirtualMachineConfiguration()
configuration.cpuCount = 4
configuration.memorySize = 4 << 30
let loader = VZLinuxBootLoader(kernelURL: URL(fileURLWithPath: args[1]))
// The shares have to be there before init.sh, which is in one of them.
let start = "mount -t proc proc /proc; modprobe virtiofs; mount -t virtiofs src /src; mount -t virtiofs out /out; exec /bed/init.sh"
loader.commandLine = "console=hvc0 root=/dev/vda rw quiet panic=-1 init=/bin/bash -- -c \"date -s @\(Int(Date().timeIntervalSince1970)); \(start)\""
configuration.bootLoader = loader
let serial = VZVirtioConsoleDeviceSerialPortConfiguration()
serial.attachment = VZFileHandleSerialPortAttachment(fileHandleForReading: nil, fileHandleForWriting: .standardOutput)
configuration.serialPorts = [serial]
configuration.entropyDevices = [VZVirtioEntropyDeviceConfiguration()]
configuration.storageDevices = [VZVirtioBlockDeviceConfiguration(
    attachment: try VZDiskImageStorageDeviceAttachment(url: URL(fileURLWithPath: args[2]), readOnly: false))]
configuration.directorySharingDevices = [("src", args[3], true), ("out", args[4], false)].map { tag, path, readOnly in
    let device = VZVirtioFileSystemDeviceConfiguration(tag: tag)
    device.share = VZSingleDirectoryShare(directory: VZSharedDirectory(url: URL(fileURLWithPath: path), readOnly: readOnly))
    return device
}
try configuration.validate()

final class Watch: NSObject, VZVirtualMachineDelegate {
    func guestDidStop(_ machine: VZVirtualMachine) { exit(0) }
    func virtualMachine(_ machine: VZVirtualMachine, didStopWithError error: Error) { fail(error) }
}
func fail(_ error: Error) -> Never {
    FileHandle.standardError.write(Data("machine: \(error)\n".utf8))
    exit(1)
}
let watch = Watch()
let machine = VZVirtualMachine(configuration: configuration)
machine.delegate = watch
machine.start { if case .failure(let error) = $0 { fail(error) } }
dispatchMain()
