// 硬链接、inode 生命周期及锁顺序经过 OpenAI Codex 协作修改，详见 reports/lab4.md。
// 接口参考：https://learningos.cn/rCore-Tutorial-Guide/chapter6/4exercise.html
use super::{
    block_cache_sync_all, get_block_cache, BlockDevice, DirEntry, DiskInode, DiskInodeType,
    EasyFileSystem, DIRENT_SZ,
};
use crate::layout::NAME_LENGTH_LIMIT;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use spin::{Mutex, MutexGuard};
/// Virtual filesystem layer over easy-fs
pub struct Inode {
    block_id: usize,
    block_offset: usize,
    fs: Arc<Mutex<EasyFileSystem>>,
    block_device: Arc<dyn BlockDevice>,
}

impl Inode {
    fn valid_name(name: &str) -> bool {
        !name.is_empty()
            && name.len() <= NAME_LENGTH_LIMIT
            && name != "."
            && name != ".."
            && !name.contains('/')
            && !name.as_bytes().contains(&0)
    }

    fn cached_inode(&self, inode_id: u32, fs: &mut EasyFileSystem) -> Arc<Inode> {
        if let Some(inode) = fs
            .inode_cache
            .get(&inode_id)
            .and_then(|inode| inode.upgrade())
        {
            return inode;
        }
        let (block_id, block_offset) = fs.get_disk_inode_pos(inode_id);
        let inode = Arc::new(Self::new(
            block_id,
            block_offset,
            Arc::clone(&self.fs),
            Arc::clone(&self.block_device),
        ));
        fs.inode_cache.insert(inode_id, Arc::downgrade(&inode));
        inode
    }

    /// Create a vfs inode
    pub fn new(
        block_id: u32,
        block_offset: usize,
        fs: Arc<Mutex<EasyFileSystem>>,
        block_device: Arc<dyn BlockDevice>,
    ) -> Self {
        Self {
            block_id: block_id as usize,
            block_offset,
            fs,
            block_device,
        }
    }
    /// Call a function over a disk inode to read it
    fn read_disk_inode<V>(&self, f: impl FnOnce(&DiskInode) -> V) -> V {
        get_block_cache(self.block_id, Arc::clone(&self.block_device))
            .lock()
            .read(self.block_offset, f)
    }
    /// Call a function over a disk inode to modify it
    fn modify_disk_inode<V>(&self, f: impl FnOnce(&mut DiskInode) -> V) -> V {
        get_block_cache(self.block_id, Arc::clone(&self.block_device))
            .lock()
            .modify(self.block_offset, f)
    }
    /// Find inode under a disk inode by name
    fn find_inode_id(&self, name: &str, disk_inode: &DiskInode) -> Option<u32> {
        // assert it is a directory
        assert!(disk_inode.is_dir());
        let file_count = (disk_inode.size as usize) / DIRENT_SZ;
        let mut dirent = DirEntry::empty();
        for i in 0..file_count {
            assert_eq!(
                disk_inode.read_at(DIRENT_SZ * i, dirent.as_bytes_mut(), &self.block_device,),
                DIRENT_SZ,
            );
            if dirent.name() == name {
                return Some(dirent.inode_id() as u32);
            }
        }
        None
    }
    fn get_inode_offset(&self, inode_id: u32, name: &str, disk_inode: &DiskInode) -> Option<usize> {
        assert!(disk_inode.is_dir());
        let mut dirent = DirEntry::empty();

        let num_files = (disk_inode.size as usize) / DIRENT_SZ;
        for i in 0..num_files {
            assert_eq!(
                disk_inode.read_at(DIRENT_SZ * i, dirent.as_bytes_mut(), &self.block_device,),
                DIRENT_SZ,
            );
            if dirent.inode_id() == inode_id && dirent.name() == name {
                return Some(i);
            }
        }

        None
    }
    /// Get the inode number from its disk location.
    pub fn get_inode_id(&self) -> u32 {
        let fs = self.fs.lock();
        self.inode_id(&fs)
    }

    fn inode_id(&self, fs: &EasyFileSystem) -> u32 {
        let inode_size = core::mem::size_of::<DiskInode>();
        let inodes_per_block = crate::BLOCK_SZ / inode_size;

        // inode 0 位于 inode 区的开头。
        let (start_block, _) = fs.get_disk_inode_pos(0);

        let relative_block = self.block_id - start_block as usize;
        let index_in_block = self.block_offset / inode_size;

        (relative_block * inodes_per_block + index_in_block) as u32
    }
    /// get num ref of the file
    pub fn get_inode_cnt(&self, inode_id: u32, disk_inode: &DiskInode) -> usize {
        assert!(disk_inode.is_dir());
        let mut dirent = DirEntry::empty();
        let mut total_num: usize = 0;

        let num_files = (disk_inode.size as usize) / DIRENT_SZ;
        for i in 0..num_files {
            assert_eq!(
                disk_inode.read_at(DIRENT_SZ * i, dirent.as_bytes_mut(), &self.block_device,),
                DIRENT_SZ,
            );
            if dirent.inode_id() == inode_id {
                total_num += 1;
            }
        }

        total_num
    }
    /// whether it is dir
    pub fn is_dir(&self) -> bool {
        self.read_disk_inode(|disk_inode| disk_inode.is_dir())
    }
    /// whether it is file
    pub fn is_file(&self) -> bool {
        self.read_disk_inode(|disk_inode| disk_inode.is_file())
    }
    /// Count entries in this directory pointing to the given inode.
    pub fn get_num_links(&self, inode_id: u32) -> u32 {
        let _fs = self.fs.lock();
        self.read_disk_inode(|disk_inode| self.get_inode_cnt(inode_id, disk_inode) as u32)
    }
    /// Find inode under current inode by name
    pub fn find(&self, name: &str) -> Option<Arc<Inode>> {
        if !Self::valid_name(name) {
            return None;
        }
        let mut fs = self.fs.lock();
        let inode_id = self.read_disk_inode(|disk_inode| self.find_inode_id(name, disk_inode))?;
        Some(self.cached_inode(inode_id, &mut fs))
    }
    /// Add a directory entry pointing to an existing inode.
    pub fn linkat(&self, old_name: &str, new_name: &str) -> bool {
        if !Self::valid_name(old_name) || !Self::valid_name(new_name) {
            return false;
        }
        let mut fs = self.fs.lock();
        if self
            .read_disk_inode(|dir| self.find_inode_id(new_name, dir))
            .is_some()
        {
            return false;
        }
        if let Some(inode_id) =
            self.read_disk_inode(|disk_inode| self.find_inode_id(old_name, disk_inode))
        {
            let new_dirent = DirEntry::new(new_name, inode_id);

            self.modify_disk_inode(|root_inode| {
                let num_files = (root_inode.size as usize) / DIRENT_SZ;
                let new_size = (num_files + 1) * DIRENT_SZ;

                self.increase_size(new_size as u32, root_inode, &mut fs);
                root_inode.write_at(
                    num_files * DIRENT_SZ,
                    new_dirent.as_bytes(),
                    &self.block_device,
                );
            });
            block_cache_sync_all();
            return true;
        }
        false
    }

    /// Remove a directory entry, deferring reclamation while handles are open.
    pub fn unlinkat(&self, name: &str) -> bool {
        if !Self::valid_name(name) {
            return false;
        }
        let mut fs = self.fs.lock();
        let Some(inode_id) =
            self.read_disk_inode(|disk_inode| self.find_inode_id(name, disk_inode))
        else {
            return false;
        };
        let inode_offset = self
            .read_disk_inode(|disk_inode| self.get_inode_offset(inode_id, name, disk_inode))
            .unwrap();
        let need_remove =
            self.read_disk_inode(|disk_inode| self.get_inode_cnt(inode_id, disk_inode)) == 1;

        let mut dirent = DirEntry::empty();

        self.modify_disk_inode(|root_inode| {
            let num_files = root_inode.size as usize / DIRENT_SZ;
            let new_size = (num_files - 1) * DIRENT_SZ;

            if inode_offset != num_files - 1 {
                root_inode.read_at(
                    DIRENT_SZ * (num_files - 1),
                    dirent.as_bytes_mut(),
                    &self.block_device,
                );
                root_inode.write_at(
                    inode_offset * DIRENT_SZ,
                    dirent.as_bytes(),
                    &self.block_device,
                );
            }

            self.decrease_size(new_size as u32, root_inode, &mut fs);
        });

        // The root inode's cache lock must be released before touching a
        // different inode: both inodes can reside in the same disk block.
        if need_remove {
            let is_open = fs
                .inode_cache
                .get(&inode_id)
                .is_some_and(|inode| inode.strong_count() != 0);
            if is_open {
                fs.unlinked_inodes.insert(inode_id);
            } else {
                self.remove_disk_inode(inode_id, &mut fs);
            }
        }
        block_cache_sync_all();
        true
    }

    /// Reclaim an inode only after all its links and handles are gone.
    fn remove_disk_inode(&self, inode_id: u32, fs: &mut MutexGuard<EasyFileSystem>) {
        let (block_id, block_offset) = fs.get_disk_inode_pos(inode_id);

        let blocks = get_block_cache(block_id as usize, Arc::clone(&self.block_device))
            .lock()
            .modify(block_offset, |disk_inode: &mut DiskInode| {
                disk_inode.clear_size(&self.block_device)
            });

        for block in blocks {
            fs.dealloc_data(block);
        }

        fs.dealloc_inode(inode_id);
        fs.inode_cache.remove(&inode_id);
    }

    /// Increase the size of a disk inode
    fn increase_size(
        &self,
        new_size: u32,
        disk_inode: &mut DiskInode,
        fs: &mut MutexGuard<EasyFileSystem>,
    ) {
        if new_size < disk_inode.size {
            return;
        }
        let blocks_needed = disk_inode.blocks_num_needed(new_size);
        let mut v: Vec<u32> = Vec::new();
        for _ in 0..blocks_needed {
            v.push(fs.alloc_data());
        }
        disk_inode.increase_size(new_size, v, &self.block_device);
    }
    /// Shrink a directory while retaining the remaining directory entries.
    fn decrease_size(
        &self,
        new_size: u32,
        disk_inode: &mut DiskInode,
        fs: &mut MutexGuard<EasyFileSystem>,
    ) {
        assert!(disk_inode.is_dir());
        assert!(new_size <= disk_inode.size);
        if new_size == disk_inode.size {
            return;
        }

        // Directories are small here. Rebuild their block layout so shrinking
        // across direct/indirect block boundaries also releases unused blocks.
        let mut entries = alloc::vec![0u8; new_size as usize];
        assert_eq!(
            disk_inode.read_at(0, &mut entries, &self.block_device),
            entries.len()
        );
        for block in disk_inode.clear_size(&self.block_device) {
            fs.dealloc_data(block);
        }
        self.increase_size(new_size, disk_inode, fs);
        assert_eq!(
            disk_inode.write_at(0, &entries, &self.block_device),
            entries.len()
        );
    }
    /// Create inode under current inode by name
    pub fn create(&self, name: &str) -> Option<Arc<Inode>> {
        if !Self::valid_name(name) {
            return None;
        }
        let mut fs = self.fs.lock();
        let op = |root_inode: &DiskInode| {
            // assert it is a directory
            assert!(root_inode.is_dir());
            // has the file been created?
            self.find_inode_id(name, root_inode)
        };
        if self.read_disk_inode(op).is_some() {
            return None;
        }
        // create a new file
        // alloc a inode with an indirect block
        let new_inode_id = fs.alloc_inode();
        // initialize inode
        let (new_inode_block_id, new_inode_block_offset) = fs.get_disk_inode_pos(new_inode_id);
        get_block_cache(new_inode_block_id as usize, Arc::clone(&self.block_device))
            .lock()
            .modify(new_inode_block_offset, |new_inode: &mut DiskInode| {
                new_inode.initialize(DiskInodeType::File);
            });
        self.modify_disk_inode(|root_inode| {
            // append file in the dirent
            let file_count = (root_inode.size as usize) / DIRENT_SZ;
            let new_size = (file_count + 1) * DIRENT_SZ;
            // increase size
            self.increase_size(new_size as u32, root_inode, &mut fs);
            // write dirent
            let dirent = DirEntry::new(name, new_inode_id);
            root_inode.write_at(
                file_count * DIRENT_SZ,
                dirent.as_bytes(),
                &self.block_device,
            );
        });

        block_cache_sync_all();
        // return inode
        Some(self.cached_inode(new_inode_id, &mut fs))
        // release efs lock automatically by compiler
    }
    /// List inodes under current inode
    pub fn ls(&self) -> Vec<String> {
        let _fs = self.fs.lock();
        self.read_disk_inode(|disk_inode| {
            let file_count = (disk_inode.size as usize) / DIRENT_SZ;
            let mut v: Vec<String> = Vec::new();
            for i in 0..file_count {
                let mut dirent = DirEntry::empty();
                assert_eq!(
                    disk_inode.read_at(i * DIRENT_SZ, dirent.as_bytes_mut(), &self.block_device,),
                    DIRENT_SZ,
                );
                v.push(String::from(dirent.name()));
            }
            v
        })
    }
    /// Read data from current inode
    pub fn read_at(&self, offset: usize, buf: &mut [u8]) -> usize {
        let _fs = self.fs.lock();
        self.read_disk_inode(|disk_inode| disk_inode.read_at(offset, buf, &self.block_device))
    }
    /// Write data to current inode
    pub fn write_at(&self, offset: usize, buf: &[u8]) -> usize {
        let mut fs = self.fs.lock();
        let size = self.modify_disk_inode(|disk_inode| {
            self.increase_size((offset + buf.len()) as u32, disk_inode, &mut fs);
            disk_inode.write_at(offset, buf, &self.block_device)
        });
        block_cache_sync_all();
        size
    }
    /// Clear the data in current inode
    pub fn clear(&self) {
        let mut fs = self.fs.lock();
        self.modify_disk_inode(|disk_inode| {
            let size = disk_inode.size;
            let data_blocks_dealloc = disk_inode.clear_size(&self.block_device);
            assert!(data_blocks_dealloc.len() == DiskInode::total_blocks(size) as usize);
            for data_block in data_blocks_dealloc.into_iter() {
                fs.dealloc_data(data_block);
            }
        });
        block_cache_sync_all();
    }
}

impl Drop for Inode {
    fn drop(&mut self) {
        let mut fs = self.fs.lock();
        let inode_id = self.inode_id(&fs);
        // A concurrent lookup may already have replaced an expired weak
        // handle. Its new inode object must not be reclaimed by this drop.
        let is_current = fs
            .inode_cache
            .get(&inode_id)
            .is_some_and(|inode| core::ptr::eq(inode.as_ptr(), self));
        if is_current && fs.unlinked_inodes.remove(&inode_id) {
            self.remove_disk_inode(inode_id, &mut fs);
            block_cache_sync_all();
        }
    }
}
