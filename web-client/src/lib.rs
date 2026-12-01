use wasm_bindgen::prelude::*;
use wasm_bindgen::JsValue;
use js_sys::{Object, Array, Reflect};
use prost::Message;

// Manual protobuf definitions
mod kdb_proto;
use kdb_proto::*;

// Waveform data provider
mod waveform_provider;
pub use waveform_provider::WaveformDataProvider;

// OPFS cache
mod opfs_cache;

// CWDK magic number: "CWDK" in little-endian
const CWDK_MAGIC: u32 = 0x4B445743;

// Number of records aggregated into a single batched store call.
const STORE_BATCH_SIZE: usize = 20000;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = console)]
    fn log(s: &str);
}

// IndexedDB operations - called through JS wrapper functions
#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = window)]
    fn store_knowledge_base(id: &str, data: &JsValue) -> js_sys::Promise;

    #[wasm_bindgen(js_namespace = window)]
    fn store_signals_opfs(bytes: &[u8], kdb_id: &str) -> js_sys::Promise;

    #[wasm_bindgen(js_namespace = window)]
    fn store_drivers_opfs(bytes: &[u8], kdb_id: &str) -> js_sys::Promise;

    #[wasm_bindgen(js_namespace = window)]
    fn store_modules_opfs(bytes: &[u8], kdb_id: &str) -> js_sys::Promise;

    #[wasm_bindgen(js_namespace = window)]
    fn store_signal_defs_opfs(bytes: &[u8], kdb_id: &str) -> js_sys::Promise;

    #[wasm_bindgen(js_namespace = window)]
    fn store_source_file_info(id: u32, path: &str, name: &str, full_name: &str, total_lines: u32, line_index_offset: &[i32], kdb_id: &str) -> js_sys::Promise;

    #[wasm_bindgen(js_namespace = window)]
    fn store_source_file_content_opfs(id: u32, content: &[u8], kdb_id: &str) -> js_sys::Promise;

    #[wasm_bindgen(js_namespace = window)]
    fn get_source_file_content_by_range(file_id: u32, start_byte: u32, end_byte: u32, kdb_id: &str) -> js_sys::Promise;

    #[wasm_bindgen(js_namespace = window)]
    fn clear_kdb_data(kdb_id: &str) -> js_sys::Promise;

    #[wasm_bindgen(js_namespace = window, js_name = report_kdb_progress)]
    fn report_kdb_progress(step: u32, total: u32, message: &str);

    #[wasm_bindgen(js_namespace = window, js_name = report_heartbeat)]
    fn report_heartbeat();
}

/// Total number of discrete "unpacking to local storage" steps reported to the UI.
const KDB_STORE_TOTAL_STEPS: u32 = 6;

fn report_step(step: u32, message: &str) {
    report_kdb_progress(step, KDB_STORE_TOTAL_STEPS, message);
}

/// How often (in records) to emit a heartbeat from inside a serialization loop.
const HEARTBEAT_EVERY: u32 = 20000;

fn keep_heartbeat_alive(count: u32, every: u32) {
    if every > 0 && count % every == 0 {
        report_heartbeat();
    }
}

macro_rules! console_log {
    ($($t:tt)*) => (log(&format_args!($($t)*).to_string()))
}

fn now_ts() -> String {
    let d = js_sys::Date::new_0();
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        d.get_hours(),
        d.get_minutes(),
        d.get_seconds(),
        d.get_milliseconds()
    )
}

macro_rules! store_log {
    ($($arg:tt)*) => {{
        log(&format!("[{}] {}", now_ts(), format!($($arg)*)));
    }};
}

// ============================================
// Streaming KDB Parser — Approach B (§3.9)
// ============================================
// Downloads the KDB in chunks via JS, then feeds the complete compressed
// data to WASM in one shot. The key memory saving is on the JS side:
// instead of accumulating `chunks[]` and then creating a separate `combined`
// buffer, the JS side writes directly into a single growing Uint8Array,
// eliminating the intermediate chunks[] array and the copy into combined.
//
// Usage from JS:
//   const parser = KdbStreamParser.create(kdbId, totalCompressedSize);
//   // after all chunks received:
//   parser.feed_complete(kdbData);  // validate header + trigger decompress + parse
//   parser.finalize();              // free decompressed buffer
//   const name = await parser.store_async();  // store to IndexedDB/OPFS

#[wasm_bindgen]
pub struct KdbStreamParser {
    kdb_id: String,
    /// Parsed KDB data (stored between finalize and store)
    kdb_data: Option<KnowledgeBase>,
    design_name: Option<String>,
    error: Option<String>,
    /// Whether finalize has been called
    finalized: bool,
}

#[wasm_bindgen]
impl KdbStreamParser {
    /// Create a new streaming parser.
    pub fn create(kdb_id: &str) -> KdbStreamParser {
        KdbStreamParser {
            kdb_id: kdb_id.to_string(),
            kdb_data: None,
            design_name: None,
            error: None,
            finalized: false,
        }
    }

    /// Feed the complete compressed KDB data (including the 8-byte header).
    /// Validates the magic number, decompresses, and parses the protobuf.
    /// Call finalize() after this to free memory, then store_async() to persist.
    pub fn feed_complete(&mut self, data: &[u8]) -> Result<(), JsValue> {
        if self.finalized {
            return Err(JsValue::from_str("Parser already finalized"));
        }

        if data.len() < 8 {
            return Err(JsValue::from_str("KDB data too small for 8-byte header"));
        }

        // Validate magic
        let magic = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
        if magic != CWDK_MAGIC {
            return Err(JsValue::from_str(&format!(
                "Invalid KDB magic number: 0x{:08X}", magic
            )));
        }

        let original_size = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
        console_log!("[WASM] Streaming: magic OK, original_size={}, compressed={}",
            original_size, data.len() - 8);

        // Decompress
        report_step(1, "Decompressing KDB...");
        let compressed_data = &data[8..];
        let decompressed = match decompress_zstd(compressed_data, original_size) {
            Ok(d) => d,
            Err(e) => return Err(JsValue::from_str(&format!("Decompression failed: {}", e))),
        };
        console_log!("[WASM] Streaming: decompressed {} bytes", decompressed.len());

        // Parse protobuf
        report_step(2, "Parsing KDB structure...");
        let kdb_data = match parse_kdb_protobuf(&decompressed) {
            Ok(d) => d,
            Err(e) => {
                console_log!("[WASM] Protobuf parsing failed: {}, using mock data", e);
                create_mock_kdb_data(&self.kdb_id)
            }
        };

        // Free decompressed buffer before the (long) store phase
        drop(decompressed);

        let project_name = kdb_data.header.as_ref()
            .map(|h| h.project_name.clone())
            .unwrap_or_else(|| self.kdb_id.clone());

        self.design_name = Some(project_name);
        self.kdb_data = Some(kdb_data);
        Ok(())
    }

    /// Finalize: free the parsed data from memory (after store_async).
    /// Returns the design name.
    pub fn finalize(&mut self) -> Result<String, JsValue> {
        if self.finalized {
            if let Some(ref name) = self.design_name {
                return Ok(name.clone());
            }
            return Err(JsValue::from_str(self.error.as_deref().unwrap_or("Unknown error")));
        }
        self.finalized = true;

        // Free the parsed KDB data
        self.kdb_data = None;

        self.design_name.clone()
            .ok_or_else(|| JsValue::from_str("No parsed data"))
    }

    /// After feed_complete(), call this to store the parsed data to IndexedDB/OPFS.
    /// Returns the design name on success.
    pub async fn store_async(&mut self) -> Result<String, JsValue> {
        let kdb_data = self.kdb_data.take()
            .ok_or_else(|| JsValue::from_str("No parsed data to store"))?;
        let project_name = self.design_name.clone()
            .unwrap_or_else(|| self.kdb_id.clone());

        // Clear existing data for this KDB
        console_log!("[WASM] Clearing existing data for KDB: {}", self.kdb_id);
        let clear_promise = clear_kdb_data(&self.kdb_id);
        wasm_bindgen_futures::JsFuture::from(clear_promise).await?;

        // Store to IndexedDB/OPFS
        store_log!("[WASM] Storing KDB data to IndexedDB...");
        store_kdb_to_indexeddb(kdb_data, &self.kdb_id).await?;

        store_log!("[WASM] KDB stored successfully: {}", project_name);
        Ok(project_name)
    }
}

// ============================================
// Original batch parser (kept for backward compat / URL/bytes paths)
// ============================================

/// Parse KDB file and store directly to IndexedDB
/// Returns the design name on success
#[wasm_bindgen]
pub async fn parse_and_store_kdb(kdb_id: &str, data: &[u8]) -> Result<String, JsValue> {
    console_log!("[WASM] Starting KDB parsing for: {}", kdb_id);

    if data.len() < 8 {
        return Err(JsValue::from_str("KDB file too small"));
    }

    let magic = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
    console_log!("[WASM] Magic number: 0x{:08X}", magic);

    if magic != CWDK_MAGIC {
        return Err(JsValue::from_str(&format!(
            "Invalid KDB magic number: 0x{:08X}", magic
        )));
    }

    let original_size = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
    console_log!("[WASM] Original size: {} bytes", original_size);

    let compressed_data = &data[8..];
    console_log!("[WASM] Compressed size: {} bytes", compressed_data.len());

    report_step(1, "Decompressing KDB...");
    let decompressed = match decompress_zstd(compressed_data, original_size) {
        Ok(data) => data,
        Err(e) => return Err(JsValue::from_str(&format!("Decompression failed: {}", e))),
    };

    console_log!("[WASM] Decompressed {} bytes", decompressed.len());

    report_step(2, "Parsing KDB structure...");
    let kdb_data = match parse_kdb_protobuf(&decompressed) {
        Ok(data) => {
            console_log!("[WASM] Parsed KDB: {} modules, {} signal instances",
                data.modules.len(), data.all_signal_insts.len());
            data
        }
        Err(e) => {
            console_log!("[WASM] Protobuf parsing failed: {}, using mock data", e);
            create_mock_kdb_data(kdb_id)
        }
    };

    drop(decompressed);

    let project_name = kdb_data.header.as_ref()
        .map(|h| h.project_name.clone())
        .unwrap_or_else(|| kdb_id.to_string());

    console_log!("[WASM] Clearing existing data for KDB: {}", kdb_id);
    let clear_promise = clear_kdb_data(kdb_id);
    wasm_bindgen_futures::JsFuture::from(clear_promise).await?;

    store_log!("[WASM] Storing KDB data to IndexedDB...");
    store_kdb_to_indexeddb(kdb_data, kdb_id).await?;

    store_log!("[WASM] KDB parsed and stored successfully: {}", project_name);
    Ok(project_name)
}

/// Decompress zstd data using pure Rust ruzstd
fn decompress_zstd(compressed: &[u8], original_size: usize) -> Result<Vec<u8>, String> {
    console_log!("[WASM] Decompressing {} bytes (expected: {})...", compressed.len(), original_size);

    let mut decompressed = Vec::with_capacity(original_size);
    let mut decoder = ruzstd::frame_decoder::FrameDecoder::new();
    match decoder.decode_all(compressed, &mut decompressed) {
        Ok(_) => {
            console_log!("[WASM] Decompressed {} bytes", decompressed.len());
            if decompressed.len() != original_size {
                console_log!("[WASM] WARNING: Decompressed size mismatch (expected {}, got {})",
                    original_size, decompressed.len());
            }
            Ok(decompressed)
        }
        Err(e) => {
            console_log!("[WASM] FrameDecoder failed: {:?}", e);
            // Try decode_all_to_vec as fallback (needs a Vec, passes input separately)
            let mut decompressed2 = Vec::with_capacity(original_size);
            let mut decoder2 = ruzstd::frame_decoder::FrameDecoder::new();
            match decoder2.decode_all_to_vec(compressed, &mut decompressed2) {
                Ok(()) => {
                    console_log!("[WASM] FrameDecoder decode_all_to_vec decompressed {} bytes", decompressed2.len());
                    Ok(decompressed2)
                }
                Err(e2) => Err(format!("Failed to decompress zstd: {:?} (first: {:?})", e2, e))
            }
        }
    }
}

/// Parse protobuf data using prost
fn parse_kdb_protobuf(data: &[u8]) -> Result<KnowledgeBase, String> {
    console_log!("[WASM] Parsing protobuf data...");
    console_log!("[WASM] Data size: {} bytes", data.len());

    let hex_str: String = data.iter().take(100).map(|b| format!("{:02x}", b)).collect::<Vec<_>>().join(" ");
    console_log!("[WASM] First 100 bytes: {}", hex_str);

    match KnowledgeBase::decode(data) {
        Ok(kdb_data) => {
            console_log!("[WASM] SUCCESS! Parsed KDB: {} modules, {} signal instances",
                kdb_data.modules.len(), kdb_data.all_signal_insts.len());
            if let Some(first_mod) = kdb_data.modules.first() {
                console_log!("[WASM] First module: name='{}', parent_id={}, is_instance={}",
                    first_mod.name, first_mod.parent_module_id, first_mod.is_instance);
            }
            Ok(kdb_data)
        }
        Err(e) => {
            console_log!("[WASM] ERROR: Protobuf decode failed: {}", e);
            match KDBHeader::decode(data) {
                Ok(header) => {
                    console_log!("[WASM] Header OK: version='{}', project='{}'",
                        header.version, header.project_name);
                }
                Err(header_err) => {
                    console_log!("[WASM] Header also failed: {}", header_err);
                }
            }
            console_log!("[WASM] Manual parse attempt:");
            if data.len() >= 2 {
                let tag = data[0];
                let field_num = tag >> 3;
                let wire_type = tag & 0x07;
                console_log!("[WASM]   Byte 0: tag=0x{:02x}, field={}, wire_type={}", tag, field_num, wire_type);
            }
            Err(format!("Failed to decode protobuf: {}", e))
        }
    }
}

/// Store KDB data to IndexedDB
async fn store_kdb_to_indexeddb(mut kdb_data: KnowledgeBase, kdb_id: &str) -> Result<(), JsValue> {
    store_log!("[WASM] Storing KDB to IndexedDB: {}", kdb_id);

    let top_module_ids: Vec<u32> = kdb_data.hierarchies.iter()
        .map(|h| h.top_module_id)
        .collect();
    console_log!("[WASM] Extracted top_module_ids: {:?}", top_module_ids);

    // 1. Store knowledge base metadata
    let header = kdb_data.header.as_ref();
    let kb_obj = Object::new();
    Reflect::set(&kb_obj, &"id".into(), &kdb_id.into())?;

    let header_obj = Object::new();
    Reflect::set(&header_obj, &"version".into(), &header.map(|h| h.version.clone()).unwrap_or_default().into())?;
    Reflect::set(&header_obj, &"projectName".into(), &header.map(|h| h.project_name.clone()).unwrap_or_else(|| kdb_id.to_string()).into())?;
    Reflect::set(&header_obj, &"createdAt".into(), &header.map(|h| h.created_at.clone()).unwrap_or_default().into())?;
    Reflect::set(&kb_obj, &"header".into(), &header_obj)?;

    let hierarchies_arr = Array::new();
    for h in &kdb_data.hierarchies {
        let h_obj = Object::new();
        Reflect::set(&h_obj, &"topModuleId".into(), &h.top_module_id.into())?;
        let module_ids_arr = h.module_ids.iter().map(|&id| JsValue::from(id)).collect::<Array>();
        Reflect::set(&h_obj, &"moduleIds".into(), &module_ids_arr)?;
        hierarchies_arr.push(&h_obj);
    }
    Reflect::set(&kb_obj, &"hierarchies".into(), &hierarchies_arr)?;

    // Deduplicated user-defined type definitions (struct/union/enum/typedef).
    // Referenced from SignalDef.type_name; lets the web client jump to the exact
    // definition site instead of heuristically searching source.
    let type_defs_arr = Array::new();
    for td in &kdb_data.type_definitions {
        let td_obj = Object::new();
        Reflect::set(&td_obj, &"name".into(), &td.name.clone().into())?;
        Reflect::set(&td_obj, &"kind".into(), &JsValue::from(td.kind))?;
        Reflect::set(&td_obj, &"fileId".into(), &JsValue::from(td.file_id))?;
        Reflect::set(&td_obj, &"startLine".into(), &JsValue::from(td.start_line))?;
        Reflect::set(&td_obj, &"endLine".into(), &JsValue::from(td.end_line))?;
        Reflect::set(&td_obj, &"isPacked".into(), &JsValue::from(td.is_packed))?;
        // Enum literals (name <-> value) so the waveform viewer can display
        // enum literals instead of raw numeric values (looked up by type_name).
        if !td.enum_literals.is_empty() {
            let lits_arr = Array::new();
            for lit in &td.enum_literals {
                let lit_obj = Object::new();
                Reflect::set(&lit_obj, &"name".into(), &lit.name.clone().into())?;
                Reflect::set(&lit_obj, &"value".into(), &JsValue::from(lit.value))?;
                lits_arr.push(&lit_obj);
            }
            Reflect::set(&td_obj, &"enumLiterals".into(), &lits_arr)?;
        }
        type_defs_arr.push(&td_obj);
    }
    Reflect::set(&kb_obj, &"typeDefinitions".into(), &type_defs_arr)?;

    Reflect::set(&kb_obj, &"timestamp".into(), &(js_sys::Date::now() as u64).into())?;

    store_log!("[WASM] Storing knowledge base...");
    report_step(3, "Storing design metadata...");
    let kb_promise = store_knowledge_base(kdb_id, &kb_obj);
    match wasm_bindgen_futures::JsFuture::from(kb_promise).await {
        Ok(_) => store_log!("[WASM] Stored knowledge base successfully"),
        Err(e) => { store_log!("[WASM] Failed to store knowledge base: {:?}", e); return Err(e); }
    }

    // 2. Store source files
    let file_count = kdb_data.file_infos.len();
    store_log!("[WASM] Storing {} source files...", file_count);
    report_step(4, "Storing source files...");
    {
      let mut file_infos = std::mem::take(&mut kdb_data.file_infos).into_iter();
      let mut file_contents = std::mem::take(&mut kdb_data.file_contents).into_iter();
      let mut file_id: u32 = 0;
      let report_every: u32 = ((file_count / 50) as u32).max(1);
      while let (Some(file_info), Some(file_content)) = (file_infos.next(), file_contents.next()) {
        file_id += 1;
        if file_count > 0 && file_id % report_every == 0 {
          report_kdb_progress(4, KDB_STORE_TOTAL_STEPS,
              &format!("Storing source files... {}/{}", file_id, file_count));
        }
        let name = file_info.path.split('/').last().unwrap_or(&file_info.path);
        let info_promise = store_source_file_info(
            file_id, &file_info.path, name, &file_info.path,
            file_info.total_lines,
            &file_info.line_index_offset.iter().map(|&x| x as i32).collect::<Vec<i32>>(),
            kdb_id,
        );
        if let Err(e) = wasm_bindgen_futures::JsFuture::from(info_promise).await {
            store_log!("[WASM] Failed to store file info {}: {:?}", file_id, e);
        }
        let content_promise = store_source_file_content_opfs(file_id, &file_content.content, kdb_id);
        if let Err(e) = wasm_bindgen_futures::JsFuture::from(content_promise).await {
            store_log!("[WASM] Failed to store file content {}: {:?}", file_id, e);
        }
      }
    }
    store_log!("[WASM] Stored {} source files", file_count);
    report_kdb_progress(4, KDB_STORE_TOTAL_STEPS,
        &format!("Storing source files... {}/{}", file_count, file_count));

    // 3. Store modules + signal defs
    let module_count = kdb_data.modules.len();
    store_log!("[WASM] Storing {} modules (OPFS binary)...", module_count);
    report_step(5, &format!("Storing {} modules...", module_count));

    const MODULE_RECORD_SIZE: usize = 42;
    let mut name_pool: Vec<u8> = Vec::new();
    let mut child_pool: Vec<u8> = Vec::new();
    let mut skeleton_records: Vec<u8> = Vec::with_capacity(module_count * MODULE_RECORD_SIZE);
    for (mi, module) in kdb_data.modules.iter().enumerate() {
        keep_heartbeat_alive(mi as u32 + 1, HEARTBEAT_EVERY);
        let name_bytes = module.name.as_bytes();
        let name_off = name_pool.len() as u32;
        name_pool.extend_from_slice(name_bytes);
        let name_len = name_bytes.len() as u32;

        let (def_file_id, def_start_line, def_end_line) = match &module.definition {
            Some(d) => (d.file_id, d.start_line, d.end_line),
            None => (0u32, 0u32, 0u32),
        };
        let has_def = module.definition.is_some() as u8;

        let child_off = (child_pool.len() / 4) as u32;
        let child_count = module.child_module_ids.len() as u32;
        for &cid in &module.child_module_ids {
            child_pool.extend_from_slice(&cid.to_le_bytes());
        }

        skeleton_records.extend_from_slice(&name_off.to_le_bytes());
        skeleton_records.extend_from_slice(&name_len.to_le_bytes());
        skeleton_records.extend_from_slice(&module.parent_module_id.to_le_bytes());
        skeleton_records.extend_from_slice(&has_def.to_le_bytes());
        skeleton_records.extend_from_slice(&def_file_id.to_le_bytes());
        skeleton_records.extend_from_slice(&def_start_line.to_le_bytes());
        skeleton_records.extend_from_slice(&def_end_line.to_le_bytes());
        skeleton_records.extend_from_slice(&(module.is_instance as u8).to_le_bytes());
        skeleton_records.extend_from_slice(&module.def_module_id.to_le_bytes());
        skeleton_records.extend_from_slice(&module.signal_insts_start_id.to_le_bytes());
        skeleton_records.extend_from_slice(&child_count.to_le_bytes());
        skeleton_records.extend_from_slice(&child_off.to_le_bytes());
    }
    let name_pool_offset = (16usize + skeleton_records.len()) as u32;
    let child_pool_offset = (name_pool_offset as usize + name_pool.len()) as u32;
    let total_modules_size = (child_pool_offset as usize + child_pool.len()) as u32;
    let mut modules_buf: Vec<u8> = Vec::with_capacity(total_modules_size as usize);
    modules_buf.extend_from_slice(&(module_count as u32).to_le_bytes());
    modules_buf.extend_from_slice(&name_pool_offset.to_le_bytes());
    modules_buf.extend_from_slice(&child_pool_offset.to_le_bytes());
    modules_buf.extend_from_slice(&total_modules_size.to_le_bytes());
    modules_buf.extend_from_slice(&skeleton_records);
    modules_buf.extend_from_slice(&name_pool);
    modules_buf.extend_from_slice(&child_pool);

    let mod_promise = store_modules_opfs(&modules_buf, kdb_id);
    match wasm_bindgen_futures::JsFuture::from(mod_promise).await {
        Ok(_) => store_log!("[WASM] Stored {} modules ({} bytes)", module_count, modules_buf.len()),
        Err(e) => { store_log!("[WASM] Failed to store modules.bin: {:?}", e); return Err(e); }
    }
    drop(modules_buf);

    // module_signal_defs.bin
    let mut regions: Vec<Vec<u8>> = Vec::with_capacity(module_count);
    let mut def_counts: Vec<u32> = Vec::with_capacity(module_count);
    for (di, module) in kdb_data.modules.iter().enumerate() {
        keep_heartbeat_alive(di as u32 + 1, HEARTBEAT_EVERY);
        if (di as u32 + 1) % 2000 == 0 {
            store_log!("[WASM] Serializing signal defs... {}/{}", di + 1, module_count);
        }
        let defs = &module.signal_defs;
        def_counts.push(defs.len() as u32);

        // Serialize this module's signal-def region (structured-type fields +
        // recursive members) into the flat binary layout understood by the web
        // reader (see kdbStorage.ts get_module_signal_defs).
        let region = serialize_module_signal_defs(module);
        regions.push(region);
    }
    // File-level header: [ SIGDEF_FILE_VERSION:u32, module_count:u32, table_offset:u32 ]
    // The version lets the reader distinguish the new region layout (with a
    // per-region version + structured/member pools) from the legacy 25-byte
    // record layout, so a stale cached KDB still parses without crashing.
    let table_offset = (12usize + (module_count + 1) * 8) as u32;
    let mut cur: u32 = table_offset;
    let mut offsets: Vec<u32> = Vec::with_capacity(module_count + 1);
    for r in &regions { offsets.push(cur); cur += r.len() as u32; }
    offsets.push(cur);
    let mut sigdefs_buf: Vec<u8> = Vec::with_capacity(cur as usize);
    sigdefs_buf.extend_from_slice(&SIGDEF_FILE_VERSION.to_le_bytes());
    sigdefs_buf.extend_from_slice(&(module_count as u32).to_le_bytes());
    sigdefs_buf.extend_from_slice(&table_offset.to_le_bytes());
    for i in 0..module_count {
        sigdefs_buf.extend_from_slice(&def_counts[i].to_le_bytes());
        sigdefs_buf.extend_from_slice(&offsets[i].to_le_bytes());
    }
    sigdefs_buf.extend_from_slice(&0u32.to_le_bytes());
    sigdefs_buf.extend_from_slice(&offsets[module_count].to_le_bytes());
    for r in &regions { sigdefs_buf.extend_from_slice(r); }

    let sd_promise = store_signal_defs_opfs(&sigdefs_buf, kdb_id);
    match wasm_bindgen_futures::JsFuture::from(sd_promise).await {
        Ok(_) => store_log!("[WASM] Stored signal defs ({} bytes)", sigdefs_buf.len()),
        Err(e) => { store_log!("[WASM] Failed to store signal defs: {:?}", e); return Err(e); }
    }
    drop(sigdefs_buf);
    drop(kdb_data.modules);
    store_log!("[WASM] Stored {} modules", module_count);

    // 4. Store signal instances + drivers
    let signal_count = kdb_data.all_signal_insts.len();
    let driver_count = kdb_data.all_driver_locations.len();
    store_log!("[WASM] Storing {} signal instances + {} drivers...", signal_count, driver_count);
    report_step(6, &format!("Storing {} signals + {} drivers...", signal_count, driver_count));

    let signal_insts = std::mem::take(&mut kdb_data.all_signal_insts);
    let driver_locs = std::mem::take(&mut kdb_data.all_driver_locations);

    const SIGNAL_RECORD_SIZE: usize = 18;
    let mut signals_buf: Vec<u8> = Vec::with_capacity(signal_insts.len() * SIGNAL_RECORD_SIZE);
    for (si, s) in signal_insts.iter().enumerate() {
        keep_heartbeat_alive(si as u32 + 1, HEARTBEAT_EVERY);
        if (si as u32 + 1) % HEARTBEAT_EVERY == 0 {
            store_log!("[WASM] Serializing signals... {}/{}", si + 1, signal_count);
        }
        signals_buf.extend_from_slice(&s.msb.to_le_bytes());
        signals_buf.extend_from_slice(&s.lsb.to_le_bytes());
        signals_buf.extend_from_slice(&s.parent_module_id.to_le_bytes());
        signals_buf.extend_from_slice(&s.driver_start.to_le_bytes());
        let dc: u16 = if s.driver_count > u16::MAX as u32 { u16::MAX } else { s.driver_count as u16 };
        signals_buf.extend_from_slice(&dc.to_le_bytes());
    }
    drop(signal_insts);

    let sig_promise = store_signals_opfs(&signals_buf, kdb_id);
    match wasm_bindgen_futures::JsFuture::from(sig_promise).await {
        Ok(_) => store_log!("[WASM] Stored {} signal instances ({} bytes)", signal_count, signals_buf.len()),
        Err(e) => { store_log!("[WASM] Failed to store signals.bin: {:?}", e); return Err(e); }
    }
    drop(signals_buf);

    const DRIVER_RECORD_SIZE: usize = 14;
    let mut drivers_buf: Vec<u8> = Vec::with_capacity(driver_locs.len() * DRIVER_RECORD_SIZE);
    for (dri, d) in driver_locs.iter().enumerate() {
        keep_heartbeat_alive(dri as u32 + 1, HEARTBEAT_EVERY);
        drivers_buf.extend_from_slice(&d.driver_signal_global_id.to_le_bytes());
        drivers_buf.extend_from_slice(&d.line.to_le_bytes());
        drivers_buf.push(d.kind as u8);
        drivers_buf.push(if d.edge_triggered { 1 } else { 0 });
    }
    drop(driver_locs);

    let drv_promise = store_drivers_opfs(&drivers_buf, kdb_id);
    match wasm_bindgen_futures::JsFuture::from(drv_promise).await {
        Ok(_) => store_log!("[WASM] Stored {} drivers ({} bytes)", driver_count, drivers_buf.len()),
        Err(e) => { store_log!("[WASM] Failed to store drivers.bin: {:?}", e); return Err(e); }
    }
    drop(drivers_buf);

    Ok(())
}

// ============================================================
// module_signal_defs.bin — structured-type + recursive members
//
// The SignalDef record is a FIXED SIGDEF_REC_SIZE-byte row. Beyond the
// legacy name/type/decl/direction fields it now carries is_packed, msb/lsb,
// a typeName (into the shared name pool), an array-dim slice (into a
// 12-byte/record array-dim pool), and a recursive member slice (into a
// separate "member pool" of the same record type). Members are stored
// pre-order in the member pool; a record's memberOff (in record units)
// indexes into that pool. This keeps the flat-binary, zero-per-record-JS
// model intact while supporting arbitrary struct/union nesting.
// ============================================================
const SIGDEF_REC_SIZE: usize = 60; // fixed SignalDef record size (bytes)
const SIGDEF_VERSION: u32 = 3;     // per-region layout version
const SIGDEF_ARRDIM_SIZE: usize = 12; // array-dim record: size, msb, lsb (all u32)
// File-level magic for module_signal_defs.bin. Chosen in the high range so it
// cannot collide with a legacy file's module_count (a small integer).
const SIGDEF_FILE_VERSION: u32 = 0x4B44_4453; // "KDES" (all u32)

/// Write one SignalDef's fixed-size record into `out` at `my_index`. The
/// caller must have already serialized this def's members into the shared
/// member pool and pass the resulting `member_off`/`member_count`.
fn write_def_record(
    s: &SignalDef,
    name_pool: &mut Vec<u8>,
    arraydim_pool: &mut Vec<u8>,
    out: &mut Vec<u8>,
    my_index: usize,
    member_off: u32,
    member_count: u32,
) {
    // --- array dims (into the shared array-dim pool) ---
    let array_dim_count = s.array_dims.len() as u32;
    let array_dim_off = (arraydim_pool.len() / SIGDEF_ARRDIM_SIZE) as u32;
    for d in &s.array_dims {
        arraydim_pool.extend_from_slice(&d.size.to_le_bytes());
        arraydim_pool.extend_from_slice(&d.msb.to_le_bytes());
        arraydim_pool.extend_from_slice(&d.lsb.to_le_bytes());
    }

    // --- name / typeName (into the shared name pool) ---
    let name_off = name_pool.len() as u32;
    name_pool.extend_from_slice(s.name.as_bytes());
    let name_len = s.name.len() as u32;

    let (decl_file_id, decl_line) = match &s.declaration {
        Some(d) => (d.file_id, d.line),
        None => (0u32, 0u32),
    };
    let has_decl = s.declaration.is_some() as u8;

    let type_name_len = s.type_name.len() as u32;
    let type_name_off = if type_name_len > 0 {
        let o = name_pool.len() as u32;
        name_pool.extend_from_slice(s.type_name.as_bytes());
        o
    } else {
        0u32
    };

    let base = my_index * SIGDEF_REC_SIZE;
    let mut rec = [0u8; SIGDEF_REC_SIZE];
    rec[0..4].copy_from_slice(&name_off.to_le_bytes());
    rec[4..8].copy_from_slice(&name_len.to_le_bytes());
    rec[8..12].copy_from_slice(&(s.r#type as u32).to_le_bytes());
    rec[12] = has_decl;
    rec[13..17].copy_from_slice(&decl_file_id.to_le_bytes());
    rec[17..21].copy_from_slice(&decl_line.to_le_bytes());
    rec[21..25].copy_from_slice(&(s.direction as u32).to_le_bytes());
    rec[25] = s.is_packed as u8;
    rec[26..30].copy_from_slice(&s.msb.to_le_bytes());
    rec[30..34].copy_from_slice(&s.lsb.to_le_bytes());
    rec[34..38].copy_from_slice(&type_name_off.to_le_bytes());
    rec[38..42].copy_from_slice(&type_name_len.to_le_bytes());
    rec[42..46].copy_from_slice(&array_dim_off.to_le_bytes());
    rec[46..50].copy_from_slice(&array_dim_count.to_le_bytes());
    rec[50..54].copy_from_slice(&member_off.to_le_bytes());
    rec[54..58].copy_from_slice(&member_count.to_le_bytes());
    rec[58] = s.is_signed as u8;
    out[base..base + SIGDEF_REC_SIZE].copy_from_slice(&rec);
}

/// Single-pool recursion: the node's record AND all of its descendants live in
/// `pool`. A node's DIRECT-child records are reserved contiguously FIRST (at
/// `child_block_start`), then each child's subtree is appended after — so this
/// node's direct children stay contiguous and each child's memberOff points at
/// its own (contiguous) subtree block. This is what lets the reader pull a
/// struct's immediate members as one contiguous slice (see kdbStorage.ts).
fn write_node(
    s: &SignalDef,
    name_pool: &mut Vec<u8>,
    arraydim_pool: &mut Vec<u8>,
    pool: &mut Vec<u8>,
    reserved_index: usize,
) {
    let child_count = s.members.len() as u32;
    let child_block_start = (pool.len() / SIGDEF_REC_SIZE) as u32;
    for _ in 0..s.members.len() {
        pool.extend_from_slice(&[0u8; SIGDEF_REC_SIZE]);
    }
    for (i, c) in s.members.iter().enumerate() {
        let ci = child_block_start as usize + i;
        write_node(c, name_pool, arraydim_pool, pool, ci);
    }
    write_def_record(s, name_pool, arraydim_pool, pool, reserved_index, if child_count > 0 { child_block_start } else { 0 }, child_count);
}

/// Serialize one module's signal definitions into the flat binary region
/// consumed by the web reader (kdbStorage.ts get_module_signal_defs).
/// Layout (all little-endian):
///   version:u32, def_count:u32, namePoolLen:u32,
///   arrayDimPoolLen:u32, memberPoolLen:u32
///   name pool | array-dim pool | member pool | top-level def records
fn serialize_module_signal_defs(module: &Module) -> Vec<u8> {
    let defs = &module.signal_defs;
    let mut region_name_pool: Vec<u8> = Vec::new();
    let mut region_arraydim_pool: Vec<u8> = Vec::new();
    let mut member_pool: Vec<u8> = Vec::new();
    let mut def_records: Vec<u8> = Vec::with_capacity(defs.len() * SIGDEF_REC_SIZE);
    for s in defs {
        // Root record lives in def_records; its members (and their whole
        // subtree) live in the shared member_pool.
        let root_index = def_records.len() / SIGDEF_REC_SIZE;
        def_records.extend_from_slice(&[0u8; SIGDEF_REC_SIZE]);
        let child_count = s.members.len() as u32;
        let child_block_start = (member_pool.len() / SIGDEF_REC_SIZE) as u32;
        for _ in 0..s.members.len() {
            member_pool.extend_from_slice(&[0u8; SIGDEF_REC_SIZE]);
        }
        for (i, m) in s.members.iter().enumerate() {
            let ci = child_block_start as usize + i;
            write_node(m, &mut region_name_pool, &mut region_arraydim_pool, &mut member_pool, ci);
        }
        let member_off = if child_count > 0 { child_block_start } else { 0 };
        write_def_record(
            s,
            &mut region_name_pool,
            &mut region_arraydim_pool,
            &mut def_records,
            root_index,
            member_off,
            child_count,
        );
    }

    let mut region: Vec<u8> = Vec::with_capacity(
        20 + region_name_pool.len() + region_arraydim_pool.len() + member_pool.len() + def_records.len(),
    );
    region.extend_from_slice(&SIGDEF_VERSION.to_le_bytes());
    region.extend_from_slice(&(defs.len() as u32).to_le_bytes());
    region.extend_from_slice(&(region_name_pool.len() as u32).to_le_bytes());
    region.extend_from_slice(&(region_arraydim_pool.len() as u32).to_le_bytes());
    region.extend_from_slice(&(member_pool.len() as u32).to_le_bytes());
    region.extend_from_slice(&region_name_pool);
    region.extend_from_slice(&region_arraydim_pool);
    region.extend_from_slice(&member_pool);
    region.extend_from_slice(&def_records);
    region
}

#[cfg(test)]
mod sigdef_binary_tests {
    use super::*;

    /// Rust port of the web reader's record decoder, used to verify the writer
    /// round-trips structured types + recursive members.
    fn parse_region(region: &[u8]) -> Vec<SignalDef> {
        let read_u32 = |off: usize| u32::from_le_bytes([region[off], region[off + 1], region[off + 2], region[off + 3]]);
        let read_i32 = |off: usize| i32::from_le_bytes([region[off], region[off + 1], region[off + 2], region[off + 3]]);

        let version = read_u32(0);
        assert_eq!(version, SIGDEF_VERSION, "region version mismatch");
        let def_count = read_u32(4) as usize;
        let name_pool_len = read_u32(8) as usize;
        let arraydim_pool_len = read_u32(12) as usize;
        let member_pool_len = read_u32(16) as usize;
        let name_base = 20;
        let arraydim_base = 20 + name_pool_len;
        let member_base = 20 + name_pool_len + arraydim_pool_len;
        let def_base = 20 + name_pool_len + arraydim_pool_len + member_pool_len;

        fn read_record(
            region: &[u8],
            read_u32: &dyn Fn(usize) -> u32,
            read_i32: &dyn Fn(usize) -> i32,
            base: usize,
            name_base: usize,
            arraydim_base: usize,
            member_base: usize,
            idx: usize,
        ) -> SignalDef {
            let off = base + idx * SIGDEF_REC_SIZE;
            let name_off = read_u32(off) as usize;
            let name_len = read_u32(off + 4) as usize;
            let r#type = read_i32(off + 8);
            let has_decl = region[off + 12] != 0;
            let decl_file_id = read_u32(off + 13);
            let decl_line = read_u32(off + 17);
            let direction = read_i32(off + 21);
            let is_packed = region[off + 25] != 0;
            let msb = read_u32(off + 26);
            let lsb = read_u32(off + 30);
            let type_name_off = read_u32(off + 34) as usize;
            let type_name_len = read_u32(off + 38) as usize;
            let arraydim_off = read_u32(off + 42) as usize;
            let arraydim_count = read_u32(off + 46) as usize;
            let member_off = read_u32(off + 50) as usize;
            let member_count = read_u32(off + 54) as usize;
            let is_signed = region[off + 58] != 0;

            let name = String::from_utf8(region[name_base + name_off..name_base + name_off + name_len].to_vec()).unwrap();
            let type_name = if type_name_len > 0 {
                Some(String::from_utf8(region[name_base + type_name_off..name_base + type_name_off + type_name_len].to_vec()).unwrap())
            } else {
                None
            };
            let declaration = if has_decl {
                Some(SourceLocation { file_id: decl_file_id, line: decl_line })
            } else {
                None
            };
            let mut array_dims: Vec<u32> = Vec::new();
            for k in 0..arraydim_count {
                let ad = arraydim_base + (arraydim_off + k) * SIGDEF_ARRDIM_SIZE;
                array_dims.push(read_u32(ad));
            }
            let mut members: Vec<SignalDef> = Vec::new();
            for k in 0..member_count {
                members.push(read_record(region, read_u32, read_i32, member_base, name_base, arraydim_base, member_base, member_off + k));
            }
            SignalDef {
                name,
                r#type,
                declaration,
                direction,
                type_name: type_name.unwrap_or_default(),
                is_packed,
                array_dims: array_dims.into_iter().map(|s| SignalArrayDim { size: s, msb: 0, lsb: 0 }).collect(),
                members,
                msb,
                lsb,
                enum_literals: vec![],
                is_signed: false,
                is_signed,
            }
        }

        let mut out = Vec::with_capacity(def_count);
        for i in 0..def_count {
            out.push(read_record(region, &read_u32, &read_i32, def_base, name_base, arraydim_base, member_base, i));
        }
        out
    }

    fn leaf(name: &str, r#type: i32) -> SignalDef {
        SignalDef {
            name: name.to_string(),
            r#type,
            declaration: Some(SourceLocation { file_id: 1, line: 1 }),
            direction: PortDirection::Input as i32,
            type_name: String::new(),
            is_packed: false,
            array_dims: vec![],
            members: vec![],
            msb: 0,
            lsb: 0,
            enum_literals: vec![],
            is_signed: false,
        }
    }

    #[test]
    fn roundtrip_struct_with_nested_members_and_array() {
        // A packed struct `req_t` with: a nested struct member `hdr` (with two
        // leaf fields `op` and `addr`), a leaf `data[3:0]` (array dim), and a
        // packed leaf `valid`.
        let mut nested = leaf("hdr", SignalType::Struct as i32);
        nested.type_name = "hdr_t".to_string();
        nested.is_packed = true;
        nested.members = vec![
            { let mut m = leaf("op", SignalType::Logic as i32); m.msb = 3; m.lsb = 0; m },
            { let mut m = leaf("addr", SignalType::Logic as i32); m.msb = 31; m.lsb = 0; m },
        ];

        let mut data = leaf("data", SignalType::Logic as i32);
        data.array_dims = vec![SignalArrayDim { size: 4, msb: 3, lsb: 0 }];

        let mut req = leaf("req", SignalType::PackedStruct as i32);
        req.type_name = "req_t".to_string();
        req.is_packed = true;
        req.members = vec![nested, data, { let mut m = leaf("valid", SignalType::Logic as i32); m.msb = 0; m.lsb = 0; m }];

        let module = Module {
            name: "u_dut".to_string(),
            parent_module_id: 0,
            definition: Some(ModuleSourceLocation { file_id: 1, start_line: 1, end_line: 10 }),
            signal_defs: vec![
                req,
                leaf("clk", SignalType::Wire as i32),
            ],
            is_instance: false,
            child_module_ids: vec![],
            def_module_id: 0,
            signal_insts_start_id: 0,
        };

        let region = serialize_module_signal_defs(&module);
        let parsed = parse_region(&region);

        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].name, "req");
        assert_eq!(parsed[0].r#type, SignalType::PackedStruct as i32);
        assert_eq!(parsed[0].type_name, "req_t");
        assert!(parsed[0].is_packed);

        let members = &parsed[0].members;
        assert_eq!(members.len(), 3, "req should have 3 members");

        // nested struct member
        assert_eq!(members[0].name, "hdr");
        assert_eq!(members[0].type_name, "hdr_t");
        assert_eq!(members[0].members.len(), 2);
        assert_eq!(members[0].members[0].name, "op");
        assert_eq!(members[0].members[0].msb, 3);
        assert_eq!(members[0].members[1].name, "addr");
        assert_eq!(members[0].members[1].msb, 31);

        // array-dim member
        assert_eq!(members[1].name, "data");
        assert_eq!(members[1].array_dims.len(), 1);
        assert_eq!(members[1].array_dims[0].size, 4);
        assert_eq!(members[1].array_dims[0].msb, 3);

        // plain leaf member
        assert_eq!(members[2].name, "valid");
        assert_eq!(members[2].msb, 0);

        // sibling top-level def unaffected
        assert_eq!(parsed[1].name, "clk");
    }
}

fn create_mock_kdb_data(kdb_id: &str) -> KnowledgeBase {
    KnowledgeBase {
        header: Some(KDBHeader {
            version: "1.0.0".to_string(),
            project_name: kdb_id.to_string(),
            created_at: "2024-01-01T00:00:00Z".to_string(),
        }),
        file_infos: vec![
            SourceFileInfo {
                path: "top.v".to_string(),
                total_lines: 2,
                line_index_offset: vec![0],
            }
        ],
        file_contents: vec![
            SourceFileContent {
                content: "module top();\nendmodule".as_bytes().to_vec(),
            }
        ],
        modules: vec![
            Module {
                name: "work@tb_top".to_string(),
                parent_module_id: 0,
                definition: Some(ModuleSourceLocation {
                    file_id: 1,
                    start_line: 1,
                    end_line: 10,
                }),
                signal_defs: vec![],
                is_instance: false,
                child_module_ids: vec![2],
                def_module_id: 0,
                signal_insts_start_id: 0,
            },
            Module {
                name: "u_dut".to_string(),
                parent_module_id: 1,
                definition: Some(ModuleSourceLocation {
                    file_id: 1,
                    start_line: 5,
                    end_line: 8,
                }),
                signal_defs: vec![
                    SignalDef {
                        name: "clk".to_string(),
                        r#type: SignalType::Wire as i32,
                        declaration: Some(SourceLocation { file_id: 1, line: 6 }),
                        direction: PortDirection::Input as i32,
                        type_name: String::new(),
                        is_packed: false,
                        array_dims: vec![],
                        members: vec![],
                        msb: 0,
                        lsb: 0,
                        enum_literals: vec![],
                        is_signed: false,
                    },
                ],
                is_instance: true,
                child_module_ids: vec![],
                def_module_id: 3,
                signal_insts_start_id: 0,
            },
            Module {
                name: "work@dut".to_string(),
                parent_module_id: 0,
                definition: Some(ModuleSourceLocation {
                    file_id: 1,
                    start_line: 1,
                    end_line: 20,
                }),
                signal_defs: vec![
                    SignalDef {
                        name: "clk".to_string(),
                        r#type: SignalType::Wire as i32,
                        declaration: Some(SourceLocation { file_id: 1, line: 2 }),
                        direction: PortDirection::Input as i32,
                        type_name: String::new(),
                        is_packed: false,
                        array_dims: vec![],
                        members: vec![],
                        msb: 0,
                        lsb: 0,
                        enum_literals: vec![],
                        is_signed: false,
                    },
                ],
                is_instance: false,
                child_module_ids: vec![],
                def_module_id: 0,
                signal_insts_start_id: 0,
            },
        ],
        hierarchies: vec![
            DesignHierarchy {
                top_module_id: 1,
                module_ids: vec![1, 2, 3],
            }
        ],
        all_signal_insts: vec![
            SignalInst {
                msb: 0,
                lsb: 0,
                parent_module_id: 2,
                driver_start: 0,
                driver_count: 0,
            },
        ],
        all_driver_locations: vec![],
        type_definitions: vec![],
    }
}
