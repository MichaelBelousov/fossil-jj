//! A jj commit backend backed by a Fossil repository.
//!
//! The design follows jj's built-in backends (see `simple_backend.rs` and
//! `git_backend.rs` in `jj-lib`). Like the simple backend, objects are
//! content-addressed with BLAKE2b and serialized with the same protobuf schema
//! (`jj_lib::protos::simple_store`). Unlike the simple backend, the serialized
//! objects are not written to loose files; they are stored inside a real Fossil
//! repository as unversioned content (see [`crate::fossil`]).

use std::path::Path;
use std::path::PathBuf;
use std::pin::Pin;
use std::time::SystemTime;

use async_trait::async_trait;
use blake2::Blake2b512;
use blake2::Digest as _;
use futures::AsyncRead;
use futures::AsyncReadExt as _;
use futures::io::Cursor;
use futures::stream;
use futures::stream::BoxStream;
use futures::StreamExt as _;
use pollster::FutureExt as _;
use prost::Message as _;

use jj_lib::backend::Backend;
use jj_lib::backend::BackendError;
use jj_lib::backend::BackendResult;
use jj_lib::backend::ChangeId;
use jj_lib::backend::Commit;
use jj_lib::backend::CommitId;
use jj_lib::backend::CopyHistory;
use jj_lib::backend::CopyId;
use jj_lib::backend::CopyRecord;
use jj_lib::backend::FileId;
use jj_lib::backend::MillisSinceEpoch;
use jj_lib::backend::RelatedCopy;
use jj_lib::backend::SecureSig;
use jj_lib::backend::Signature;
use jj_lib::backend::SigningFn;
use jj_lib::backend::SymlinkId;
use jj_lib::backend::Timestamp;
use jj_lib::backend::Tree;
use jj_lib::backend::TreeId;
use jj_lib::backend::TreeValue;
use jj_lib::backend::make_root_commit;
use jj_lib::content_hash::blake2b_hash;
use jj_lib::index::Index;
use jj_lib::object_id::ObjectId as _;
use jj_lib::repo_path::RepoPath;
use jj_lib::repo_path::RepoPathBuf;
use jj_lib::repo_path::RepoPathComponentBuf;

use crate::fossil::Fossil;

// Match the simple backend's hash lengths so that change/commit ids look
// familiar and the empty-tree id is computed consistently.
const COMMIT_ID_LENGTH: usize = 64;
const CHANGE_ID_LENGTH: usize = 16;

/// File name of the backing Fossil repository inside the jj store directory.
const REPO_FILE_NAME: &str = "objects.fossil";

fn to_other_err(err: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> BackendError {
    BackendError::Other(err.into())
}

/// A jj [`Backend`] that stores its objects in a Fossil repository.
#[derive(Debug)]
pub struct FossilBackend {
    fossil: Fossil,
    root_commit_id: CommitId,
    root_change_id: ChangeId,
    empty_tree_id: TreeId,
}

impl FossilBackend {
    /// The backend name, written to `.jj/repo/store/type`.
    pub fn name() -> &'static str {
        "fossil"
    }

    fn repo_file_path(store_path: &Path) -> PathBuf {
        store_path.join(REPO_FILE_NAME)
    }

    /// Creates a new Fossil-backed store under `store_path`.
    pub fn init(store_path: &Path) -> BackendResult<Self> {
        let fossil = Fossil::create(&Self::repo_file_path(store_path)).map_err(to_other_err)?;
        let backend = Self::from_fossil(fossil);
        // Write the empty tree so that it can always be read back, mirroring the
        // simple backend, and double-check our content-addressing is stable.
        let empty_tree_id = backend
            .write_tree(RepoPath::root(), &Tree::default())
            .block_on()?;
        assert_eq!(empty_tree_id, backend.empty_tree_id);
        Ok(backend)
    }

    /// Loads an existing Fossil-backed store from `store_path`.
    pub fn load(store_path: &Path) -> Self {
        Self::from_fossil(Fossil::new(Self::repo_file_path(store_path)))
    }

    fn from_fossil(fossil: Fossil) -> Self {
        let root_commit_id = CommitId::from_bytes(&[0; COMMIT_ID_LENGTH]);
        let root_change_id = ChangeId::from_bytes(&[0; CHANGE_ID_LENGTH]);
        let empty_tree_id = TreeId::new(blake2b_hash(&Tree::default()).to_vec());
        FossilBackend {
            fossil,
            root_commit_id,
            root_change_id,
            empty_tree_id,
        }
    }

    fn get_object(
        &self,
        name: &str,
        object_type: &str,
        hash: String,
    ) -> BackendResult<Vec<u8>> {
        match self.fossil.uv_get(name).map_err(to_other_err)? {
            Some(data) => Ok(data),
            None => Err(BackendError::ObjectNotFound {
                object_type: object_type.to_owned(),
                hash,
                source: "no such unversioned object in the Fossil repository".into(),
            }),
        }
    }
}

#[async_trait]
impl Backend for FossilBackend {
    fn name(&self) -> &str {
        Self::name()
    }

    fn commit_id_length(&self) -> usize {
        COMMIT_ID_LENGTH
    }

    fn change_id_length(&self) -> usize {
        CHANGE_ID_LENGTH
    }

    fn root_commit_id(&self) -> &CommitId {
        &self.root_commit_id
    }

    fn root_change_id(&self) -> &ChangeId {
        &self.root_change_id
    }

    fn empty_tree_id(&self) -> &TreeId {
        &self.empty_tree_id
    }

    fn concurrency(&self) -> usize {
        // Each access spawns a `fossil` process that locks the SQLite
        // repository, so serialize requests.
        1
    }

    async fn read_file(
        &self,
        path: &RepoPath,
        id: &FileId,
    ) -> BackendResult<Pin<Box<dyn AsyncRead + Send>>> {
        let name = format!("files/{}", id.hex());
        let data = self
            .fossil
            .uv_get(&name)
            .map_err(to_other_err)?
            .ok_or_else(|| BackendError::ReadFile {
                path: path.to_owned(),
                id: id.clone(),
                source: "no such unversioned object in the Fossil repository".into(),
            })?;
        Ok(Box::pin(Cursor::new(data)))
    }

    async fn write_file(
        &self,
        _path: &RepoPath,
        contents: &mut (dyn AsyncRead + Send + Unpin),
    ) -> BackendResult<FileId> {
        let mut data = Vec::new();
        contents.read_to_end(&mut data).await.map_err(to_other_err)?;
        let mut hasher = Blake2b512::new();
        hasher.update(&data);
        let id = FileId::new(hasher.finalize().to_vec());
        self.fossil
            .uv_put(&format!("files/{}", id.hex()), &data)
            .map_err(to_other_err)?;
        Ok(id)
    }

    async fn read_symlink(&self, _path: &RepoPath, id: &SymlinkId) -> BackendResult<String> {
        let data = self.get_object(&format!("symlinks/{}", id.hex()), "symlink", id.hex())?;
        String::from_utf8(data).map_err(|err| BackendError::InvalidUtf8 {
            object_type: "symlink".to_owned(),
            hash: id.hex(),
            source: err.utf8_error(),
        })
    }

    async fn write_symlink(&self, _path: &RepoPath, target: &str) -> BackendResult<SymlinkId> {
        let mut hasher = Blake2b512::new();
        hasher.update(target.as_bytes());
        let id = SymlinkId::new(hasher.finalize().to_vec());
        self.fossil
            .uv_put(&format!("symlinks/{}", id.hex()), target.as_bytes())
            .map_err(to_other_err)?;
        Ok(id)
    }

    async fn read_copy(&self, _id: &CopyId) -> BackendResult<CopyHistory> {
        Err(BackendError::Unsupported(
            "The Fossil backend doesn't support copies".to_string(),
        ))
    }

    async fn write_copy(&self, _contents: &CopyHistory) -> BackendResult<CopyId> {
        Err(BackendError::Unsupported(
            "The Fossil backend doesn't support copies".to_string(),
        ))
    }

    async fn get_related_copies(&self, _copy_id: &CopyId) -> BackendResult<Vec<RelatedCopy>> {
        Err(BackendError::Unsupported(
            "The Fossil backend doesn't support copies".to_string(),
        ))
    }

    async fn read_tree(&self, _path: &RepoPath, id: &TreeId) -> BackendResult<Tree> {
        let data = self.get_object(&format!("trees/{}", id.hex()), "tree", id.hex())?;
        let proto = jj_lib::protos::simple_store::Tree::decode(&*data).map_err(to_other_err)?;
        Ok(tree_from_proto(proto))
    }

    async fn write_tree(&self, _path: &RepoPath, tree: &Tree) -> BackendResult<TreeId> {
        let proto = tree_to_proto(tree);
        let id = TreeId::new(blake2b_hash(tree).to_vec());
        self.fossil
            .uv_put(&format!("trees/{}", id.hex()), &proto.encode_to_vec())
            .map_err(to_other_err)?;
        Ok(id)
    }

    async fn read_commit(&self, id: &CommitId) -> BackendResult<Commit> {
        if *id == self.root_commit_id {
            return Ok(make_root_commit(
                self.root_change_id.clone(),
                self.empty_tree_id.clone(),
            ));
        }
        let data = self.get_object(&format!("commits/{}", id.hex()), "commit", id.hex())?;
        let proto = jj_lib::protos::simple_store::Commit::decode(&*data).map_err(to_other_err)?;
        Ok(commit_from_proto(proto))
    }

    async fn write_commit(
        &self,
        mut commit: Commit,
        sign_with: Option<&mut SigningFn>,
    ) -> BackendResult<(CommitId, Commit)> {
        assert!(commit.secure_sig.is_none(), "commit.secure_sig was set");

        if commit.parents.is_empty() {
            return Err(BackendError::Other(
                "Cannot write a commit with no parents".into(),
            ));
        }

        let mut proto = commit_to_proto(&commit);
        if let Some(sign) = sign_with {
            let data = proto.encode_to_vec();
            let sig = sign(&data).map_err(to_other_err)?;
            proto.secure_sig = Some(sig.clone());
            commit.secure_sig = Some(SecureSig { data, sig });
        }

        let id = CommitId::new(blake2b_hash(&commit).to_vec());
        self.fossil
            .uv_put(&format!("commits/{}", id.hex()), &proto.encode_to_vec())
            .map_err(to_other_err)?;
        Ok((id, commit))
    }

    fn get_copy_records(
        &self,
        _paths: Option<&[RepoPathBuf]>,
        _root: &CommitId,
        _head: &CommitId,
    ) -> BackendResult<BoxStream<'_, BackendResult<CopyRecord>>> {
        Ok(stream::empty().boxed())
    }

    fn gc(&self, _index: &dyn Index, _keep_newer: SystemTime) -> BackendResult<()> {
        // Fossil's unversioned store keeps only the latest version of each
        // named blob and never deletes referenced content on its own; there is
        // nothing safe to collect here without a full reachability scan.
        Ok(())
    }
}

// The following converters mirror the (private) helpers in jj-lib's
// `simple_backend.rs`, reusing the shared `simple_store` protobuf schema.

fn commit_to_proto(commit: &Commit) -> jj_lib::protos::simple_store::Commit {
    let mut proto = jj_lib::protos::simple_store::Commit::default();
    for parent in &commit.parents {
        proto.parents.push(parent.to_bytes());
    }
    for predecessor in &commit.predecessors {
        proto.predecessors.push(predecessor.to_bytes());
    }
    proto.root_tree = commit.root_tree.iter().map(|id| id.to_bytes()).collect();
    if !commit.conflict_labels.is_resolved() {
        proto.conflict_labels = commit.conflict_labels.as_slice().to_owned();
    }
    proto.change_id = commit.change_id.to_bytes();
    proto.description = commit.description.clone();
    proto.author = Some(signature_to_proto(&commit.author));
    proto.committer = Some(signature_to_proto(&commit.committer));
    proto
}

fn commit_from_proto(mut proto: jj_lib::protos::simple_store::Commit) -> Commit {
    // Take the signature out before re-encoding the signed data.
    let secure_sig = proto.secure_sig.take().map(|sig| SecureSig {
        data: proto.encode_to_vec(),
        sig,
    });

    let parents = proto.parents.into_iter().map(CommitId::new).collect();
    let predecessors = proto.predecessors.into_iter().map(CommitId::new).collect();
    let merge_builder: jj_lib::merge::MergeBuilder<_> =
        proto.root_tree.into_iter().map(TreeId::new).collect();
    let root_tree = merge_builder.build();
    let conflict_labels = jj_lib::conflict_labels::ConflictLabels::from_vec(proto.conflict_labels);
    let change_id = ChangeId::new(proto.change_id);
    Commit {
        parents,
        predecessors,
        root_tree,
        conflict_labels: conflict_labels.into_merge(),
        change_id,
        description: proto.description,
        author: signature_from_proto(proto.author.unwrap_or_default()),
        committer: signature_from_proto(proto.committer.unwrap_or_default()),
        secure_sig,
    }
}

fn tree_to_proto(tree: &Tree) -> jj_lib::protos::simple_store::Tree {
    let mut proto = jj_lib::protos::simple_store::Tree::default();
    for entry in tree.entries() {
        proto
            .entries
            .push(jj_lib::protos::simple_store::tree::Entry {
                name: entry.name().as_internal_str().to_owned(),
                value: Some(tree_value_to_proto(entry.value())),
            });
    }
    proto
}

fn tree_from_proto(proto: jj_lib::protos::simple_store::Tree) -> Tree {
    let entries = proto
        .entries
        .into_iter()
        .map(|proto_entry| {
            let value = tree_value_from_proto(proto_entry.value.unwrap());
            (RepoPathComponentBuf::new(proto_entry.name).unwrap(), value)
        })
        .collect();
    Tree::from_sorted_entries(entries)
}

fn tree_value_to_proto(value: &TreeValue) -> jj_lib::protos::simple_store::TreeValue {
    use jj_lib::protos::simple_store::tree_value;
    let mut proto = jj_lib::protos::simple_store::TreeValue::default();
    match value {
        TreeValue::File {
            id,
            executable,
            copy_id,
        } => {
            proto.value = Some(tree_value::Value::File(tree_value::File {
                id: id.to_bytes(),
                executable: *executable,
                copy_id: copy_id.to_bytes(),
            }));
        }
        TreeValue::Symlink(id) => {
            proto.value = Some(tree_value::Value::SymlinkId(id.to_bytes()));
        }
        TreeValue::GitSubmodule(_id) => {
            panic!("cannot store git submodules in a Fossil repository");
        }
        TreeValue::Tree(id) => {
            proto.value = Some(tree_value::Value::TreeId(id.to_bytes()));
        }
    }
    proto
}

fn tree_value_from_proto(proto: jj_lib::protos::simple_store::TreeValue) -> TreeValue {
    use jj_lib::protos::simple_store::tree_value;
    match proto.value.unwrap() {
        tree_value::Value::TreeId(id) => TreeValue::Tree(TreeId::new(id)),
        tree_value::Value::File(tree_value::File {
            id,
            executable,
            copy_id,
        }) => TreeValue::File {
            id: FileId::new(id),
            executable,
            copy_id: CopyId::new(copy_id),
        },
        tree_value::Value::SymlinkId(id) => TreeValue::Symlink(SymlinkId::new(id)),
    }
}

fn signature_to_proto(signature: &Signature) -> jj_lib::protos::simple_store::commit::Signature {
    jj_lib::protos::simple_store::commit::Signature {
        name: signature.name.clone(),
        email: signature.email.clone(),
        timestamp: Some(jj_lib::protos::simple_store::commit::Timestamp {
            millis_since_epoch: signature.timestamp.timestamp.0,
            tz_offset: signature.timestamp.tz_offset,
        }),
    }
}

fn signature_from_proto(proto: jj_lib::protos::simple_store::commit::Signature) -> Signature {
    let timestamp = proto.timestamp.unwrap_or_default();
    Signature {
        name: proto.name,
        email: proto.email,
        timestamp: Timestamp {
            timestamp: MillisSinceEpoch(timestamp.millis_since_epoch),
            tz_offset: timestamp.tz_offset,
        },
    }
}
