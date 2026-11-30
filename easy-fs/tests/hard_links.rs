// OpenAI Codex 协作编写的回归测试；测试范围见 reports/lab4.md。
use easy_fs::{BlockDevice, EasyFileSystem, BLOCK_SZ};
use std::sync::{Arc, Mutex};

struct MemoryDisk(Mutex<Vec<[u8; BLOCK_SZ]>>);

impl BlockDevice for MemoryDisk {
    fn read_block(&self, block_id: usize, buf: &mut [u8]) {
        buf.copy_from_slice(&self.0.lock().unwrap()[block_id]);
    }

    fn write_block(&self, block_id: usize, buf: &[u8]) {
        self.0.lock().unwrap()[block_id].copy_from_slice(buf);
    }
}

// The block cache is global, so exercise one filesystem in this test process.
#[test]
fn hard_links_keep_open_files_alive_and_reclaim_closed_files() {
    let device = Arc::new(MemoryDisk(Mutex::new(vec![[0; BLOCK_SZ]; 4096])));
    let fs = EasyFileSystem::create(device, 4096, 1);
    let root = EasyFileSystem::root_inode(&fs);

    let source = root.create("source").unwrap();
    let inode_id = source.get_inode_id();
    source.write_at(0, b"original");
    assert!(root.linkat("source", "alias"));
    let alias = root.find("alias").unwrap();
    assert_eq!(alias.get_inode_id(), inode_id);
    assert_eq!(root.get_num_links(inode_id), 2);
    assert!(!root.linkat("source", "alias"));
    assert!(!root.linkat("source", "source"));
    assert!(!root.linkat("missing", "new"));
    assert!(!root.unlinkat("missing"));
    assert!(root.create("").is_none());
    assert!(root.create(&"x".repeat(28)).is_none());
    assert!(!root.linkat("source", &"x".repeat(28)));

    // Remove the alias by name, then the last name while two handles survive.
    assert!(root.unlinkat("alias"));
    assert!(root.find("alias").is_none());
    assert!(root.find("source").is_some());
    assert_eq!(root.get_num_links(inode_id), 1);
    assert!(root.unlinkat("source"));
    assert_eq!(root.get_num_links(inode_id), 0);
    let replacement = root.create("source").unwrap();
    assert_ne!(replacement.get_inode_id(), inode_id);
    replacement.write_at(0, b"new file");
    let mut contents = [0u8; 8];
    assert_eq!(alias.read_at(0, &mut contents), 8);
    assert_eq!(&contents, b"original");
    drop(source);
    let other = root.create("other").unwrap();
    assert_ne!(other.get_inode_id(), inode_id);
    drop(alias);
    let recycled = root.create("recycled").unwrap();
    assert_eq!(recycled.get_inode_id(), inode_id);
    assert_eq!(recycled.read_at(0, &mut contents), 0);
    assert_eq!(replacement.read_at(0, &mut contents), 8);
    assert_eq!(&contents, b"new file");

    // Cross the directory's direct/indirect boundary and delete non-last names.
    for index in 0..450 {
        assert!(root.linkat("source", &format!("link_{index}")));
    }
    for parity in 0..2 {
        for index in (parity..450).step_by(2) {
            let name = format!("link_{index}");
            assert!(root.unlinkat(&name));
            assert!(root.find(&name).is_none());
        }
        assert_eq!(
            root.get_num_links(replacement.get_inode_id()),
            if parity == 0 { 226 } else { 1 }
        );
    }

    // Repeated double-indirect files would exhaust this disk if blocks leaked.
    let data = vec![0x5a; 200 * BLOCK_SZ];
    for _ in 0..24 {
        let file = root.create("large").unwrap();
        file.write_at(0, &data);
        drop(file);
        assert!(root.unlinkat("large"));
    }

    // More create/delete cycles than there are inode slots checks inode reuse.
    for _ in 0..4100 {
        let file = root.create("cycle").unwrap();
        drop(file);
        assert!(root.unlinkat("cycle"));
    }
    assert_eq!(root.ls().len(), 3);
}
