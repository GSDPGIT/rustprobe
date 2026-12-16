//! Inventory labels only. Platform drivers decide when firmware is relevant.

#[cfg(target_arch = "x86_64")]
pub(super) fn cpu_label() -> Option<&'static str> {
    use std::arch::x86_64::__cpuid;
    (__cpuid(1).ecx >> 31 != 0).then(|| {
        let leaf = __cpuid(0x4000_0000);
        let signature = [leaf.ebx, leaf.ecx, leaf.edx].map(u32::to_le_bytes);
        vendor(signature.as_flattened())
    })
}

#[cfg(target_arch = "x86_64")]
fn vendor(id: &[u8]) -> &'static str {
    const LABELS: &[(&[u8], &str)] = &[
        (b"KVMKVMKVM\0\0\0", "kvm"),
        (b"Linux KVM Hv", "kvm"),
        (b"TCGTCGTCGTCG", "qemu"),
        (b"Microsoft Hv", "hyper-v"),
        (b"VMwareVMware", "vmware"),
        (b"VBoxVBoxVBox", "virtualbox"),
        (b"XenVMMXenVMM", "xen"),
        #[cfg(target_os = "linux")]
        (b"bhyve bhyve ", "bhyve"),
    ];
    LABELS.iter().find_map(|&(key, value)| (id == key).then_some(value)).unwrap_or("vm")
}

#[cfg(any(windows, not(target_arch = "x86_64"), test))]
pub(super) fn firmware(fields: [Option<String>; 2]) -> Option<&'static str> {
    // A mixed vendor/product description must retain the driver's precedence.
    let text = fields.map(Option::unwrap_or_default).join(" ").to_ascii_lowercase();
    const RULES: &[(&[&str], &str)] = &[
        #[cfg(windows)]
        (&["virtual machine", "hyper-v"], "hyper-v"),
        (&["kvm", "qemu"], "kvm"),
        #[cfg(not(windows))]
        (&["amazon ec2", "google"], "kvm"),
        #[cfg(not(windows))]
        (&["microsoft"], "hyper-v"),
        (&["vmware"], "vmware"),
        #[cfg(windows)]
        (&["virtualbox"], "virtualbox"),
        #[cfg(windows)]
        (&["amazon ec2"], "kvm"),
    ];
    RULES.iter().find_map(|&(patterns, label)| {
        patterns.iter().any(|pattern| text.contains(*pattern)).then_some(label)
    })
}

scenarios!(@group check {
    mixed_firmware_keeps_the_platform_priority {
        let classify = |product: &str| firmware([None, Some(product.to_owned())]);
        assert_eq!(classify("QEMU"), Some("kvm"));
        assert_eq!(classify("unlisted"), None);
        let expected = if cfg!(windows) { "vmware" } else { "kvm" };
        assert_eq!(classify("VMware Amazon EC2"), Some(expected));
    }
});
