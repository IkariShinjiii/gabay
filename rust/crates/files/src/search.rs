//! Port of Files in electron/nativeSource.ts: names in the user's folders from Windows' search index, newest first.
//! Only names are read; nothing is indexed or stored here.
use std::ffi::c_void;
use std::mem::{offset_of, ManuallyDrop};

use serde_json::{json, Value};
use windows::core::{Interface, GUID, HSTRING};
use windows::Win32::System::Com::{CLSIDFromProgID, CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Search::{
    HACCESSOR, IAccessor, ICommandProperties, ICommandText, IDBCreateCommand, IDBCreateSession, IDBInitialize, IDBProperties, IRowset, DBBINDING,
    DBPROP, DBPROPSET, DBPART_LENGTH, DBPART_STATUS, DBPART_VALUE, DBTYPE_WSTR, DBACCESSOR_ROWDATA, DBMEMOWNER_CLIENTOWNED,
    DBPROP_COMMANDTIMEOUT, DBPROP_INIT_PROVIDERSTRING, DBSTATUS_S_ISNULL,
};
use windows::Win32::System::Variant::{VariantClear, VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_BSTR, VT_I4};

use crate::Com;

const MAX_RESULTS: usize = 8;
const TOP: u32 = 30;
const TEXT_CHARS: usize = 1024;
/// The helper's DBPROPSET_ROWSET and DBPROPSET_DBINIT; the default dialect of ICommandText.
const DBPROPSET_ROWSET: GUID = GUID::from_u128(0xc8b522be_5cf3_11ce_ade5_00aa0044773d);
const DBPROPSET_DBINIT: GUID = GUID::from_u128(0xc8b522bc_5cf3_11ce_ade5_00aa0044773d);
const DBGUID_DEFAULT: GUID = GUID::from_u128(0xc8b521fb_5cf3_11ce_ade5_00aa0044773d);

/// Up to 4 words, each letters, digits, . - _ (at most 40 UTF-16 units). Nothing else reaches the SQL.
fn words(q: &str) -> Vec<String> {
    let mut out = Vec::new();
    for w in q.split(' ').filter(|w| !w.is_empty()) {
        let clean: String = w.chars().filter(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_')).collect();
        if !clean.is_empty() && clean.encode_utf16().count() <= 40 {
            out.push(clean);
        }
        if out.len() == 4 {
            break;
        }
    }
    out
}

/// The "files" reply: a JSON array of {p, n}, or "[]".
pub(crate) fn files(q: &str) -> String {
    let words = words(q);
    if words.is_empty() {
        return "[]".into();
    }
    let home = std::env::var("USERPROFILE").unwrap_or_default();
    if home.is_empty() || home.contains('\'') {
        return "[]".into();
    }
    let mut sql = format!("SELECT TOP {TOP} System.ItemPathDisplay, System.ItemNameDisplay FROM SystemIndex WHERE SCOPE='file:{home}'");
    for w in &words {
        sql.push_str(&format!(" AND CONTAINS(System.FileName, '\"{w}*\"')"));
    }
    sql.push_str(" ORDER BY System.DateModified DESC");

    // An error anywhere means no file results; apps still work.
    let rows = match unsafe { run_sql(&sql) } {
        Ok(rows) => rows,
        Err(_) => return "[]".into(),
    };
    let mut out: Vec<Value> = Vec::new();
    for (p, name) in rows {
        // App data, hidden and dot folders are noise here.
        if p.to_lowercase().contains("\\appdata\\") || p.contains("\\.") {
            continue;
        }
        out.push(json!({ "p": p, "n": name }));
        if out.len() == MAX_RESULTS {
            break;
        }
    }
    serde_json::to_string(&out).unwrap_or_else(|_| "[]".into())
}

/// One row as the provider writes it: two text columns, each with its length and status.
#[repr(C)]
struct Row {
    path: [u16; TEXT_CHARS],
    path_len: usize,
    path_status: u32,
    name: [u16; TEXT_CHARS],
    name_len: usize,
    name_status: u32,
}

fn binding(ordinal: usize, col: usize) -> DBBINDING {
    DBBINDING {
        iOrdinal: ordinal,
        obValue: offset_of!(Row, path) + col * (offset_of!(Row, name) - offset_of!(Row, path)),
        obLength: offset_of!(Row, path_len) + col * (offset_of!(Row, name_len) - offset_of!(Row, path_len)),
        obStatus: offset_of!(Row, path_status) + col * (offset_of!(Row, name_status) - offset_of!(Row, path_status)),
        pTypeInfo: ManuallyDrop::new(None),
        pObject: std::ptr::null_mut(),
        pBindExt: std::ptr::null_mut(),
        dwPart: DBPART_VALUE.0 as u32 | DBPART_LENGTH.0 as u32 | DBPART_STATUS.0 as u32,
        dwMemOwner: DBMEMOWNER_CLIENTOWNED.0 as u32,
        eParamIO: 0,
        cbMaxLen: TEXT_CHARS * 2,
        dwFlags: 0,
        wType: DBTYPE_WSTR.0 as u16,
        bPrecision: 0,
        bScale: 0,
    }
}

/// A VARIANT holding an I4 or a BSTR, for the provider's properties.
unsafe fn variant_i4(v: i32) -> VARIANT {
    variant(VARIANT_0_0 { vt: VT_I4, wReserved1: 0, wReserved2: 0, wReserved3: 0, Anonymous: VARIANT_0_0_0 { lVal: v } })
}

fn variant(inner: VARIANT_0_0) -> VARIANT {
    VARIANT { Anonymous: VARIANT_0 { Anonymous: ManuallyDrop::new(inner) } }
}

unsafe fn variant_str(s: &str) -> VARIANT {
    let bstr = ManuallyDrop::new(windows::core::BSTR::from(s));
    variant(VARIANT_0_0 { vt: VT_BSTR, wReserved1: 0, wReserved2: 0, wReserved3: 0, Anonymous: VARIANT_0_0_0 { bstrVal: bstr } })
}

/// Runs the query on the Windows Search OLE DB provider (what the helper's OleDb connection used).
unsafe fn run_sql(sql: &str) -> windows::core::Result<Vec<(String, String)>> {
    let _com = Com::new();
    let clsid = CLSIDFromProgID(&HSTRING::from("Search.CollatorDSO"))?;
    let init: IDBInitialize = CoCreateInstance(&clsid, None, CLSCTX_INPROC_SERVER)?;

    // Extended Properties='Application=Windows'
    let mut prop = DBPROP { dwPropertyID: DBPROP_INIT_PROVIDERSTRING.0 as u32, vValue: variant_str("Application=Windows"), ..Default::default() };
    let mut set = DBPROPSET { rgProperties: &mut prop, cProperties: 1, guidPropertySet: DBPROPSET_DBINIT };
    let props: IDBProperties = init.cast()?;
    let set_result = props.SetProperties(Some(std::slice::from_mut(&mut set)));
    VariantClear(&mut prop.vValue).ok();
    set_result?;
    init.Initialize()?;

    let create_session: IDBCreateSession = init.cast()?;
    let session: IDBCreateCommand = create_session.CreateSession(None, &IDBCreateCommand::IID)?.cast()?;
    let cmd: ICommandText = session.CreateCommand(None, &ICommandText::IID)?.cast()?;
    cmd.SetCommandText(&DBGUID_DEFAULT, &HSTRING::from(sql))?;

    // CommandTimeout = 5 s, as the helper set it.
    let mut timeout = DBPROP { dwPropertyID: DBPROP_COMMANDTIMEOUT.0 as u32, vValue: variant_i4(5), ..Default::default() };
    let tset = DBPROPSET { rgProperties: &mut timeout, cProperties: 1, guidPropertySet: DBPROPSET_ROWSET };
    let cprops: ICommandProperties = cmd.cast()?;
    let timeout_result = cprops.SetProperties(&[tset]);
    VariantClear(&mut timeout.vValue).ok();
    timeout_result?;

    let mut rowset_unknown = None;
    cmd.Execute(None, &IRowset::IID, None, None, Some(&mut rowset_unknown))?;
    let Some(rowset_unknown) = rowset_unknown else { return Ok(Vec::new()) };
    let rowset: IRowset = rowset_unknown.cast()?;
    let accessor: IAccessor = rowset.cast()?;

    let bindings = [binding(1, 0), binding(2, 1)];
    let mut haccessor = HACCESSOR::default();
    accessor.CreateAccessor(DBACCESSOR_ROWDATA.0 as u32, bindings.len(), bindings.as_ptr(), std::mem::size_of::<Row>(), &mut haccessor, None)?;

    let mut out = Vec::new();
    let mut row = Box::new(std::mem::zeroed::<Row>());
    loop {
        let mut got = 0usize;
        let mut hrows = [std::ptr::null_mut::<usize>(); 16];
        rowset.GetNextRows(0, 0, &mut got, &mut hrows)?;
        if got == 0 {
            break;
        }
        // The provider allocates the HROW array (hrows[0] is null on entry) and returns it in hrows[0].
        let rows = hrows[0];
        for i in 0..got {
            let hrow = *rows.add(i);
            rowset.GetData(hrow as usize, haccessor, &mut *row as *mut Row as *mut c_void)?;
            if let (Some(p), Some(n)) = (text(&row.path, row.path_len, row.path_status), text(&row.name, row.name_len, row.name_status)) {
                out.push((p, n));
            }
        }
        rowset.ReleaseRows(got, rows as *const usize, std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut())?;
        CoTaskMemFree(Some(rows as *const c_void));
    }
    let _ = accessor.ReleaseAccessor(haccessor, None);
    Ok(out)
}

/// A text column, or None when the provider says it is null.
fn text(buf: &[u16; TEXT_CHARS], len_bytes: usize, status: u32) -> Option<String> {
    if status == DBSTATUS_S_ISNULL.0 as u32 {
        return None;
    }
    let n = (len_bytes / 2).min(TEXT_CHARS);
    Some(String::from_utf16_lossy(&buf[..n]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_keep_only_safe_characters() {
        assert_eq!(words("  a'b  (c)  "), vec!["ab", "c"]);
        assert_eq!(words("x y z w v"), vec!["x", "y", "z", "w"]);
        assert!(words("   ").is_empty());
        assert!(words(&"a".repeat(41)).is_empty());
    }

    #[test]
    fn empty_query_is_empty_list() {
        assert_eq!(files("%%%"), "[]");
    }
}

#[cfg(test)]
mod live_tests {
    use super::*;

    /// Read-only query of the search index. Prints the row count only.
    #[test]
    #[ignore]
    fn index_query_runs() {
        let home = std::env::var("USERPROFILE").unwrap_or_default();
        let rows = unsafe { run_sql(&format!("SELECT TOP 1 System.ItemPathDisplay, System.ItemNameDisplay FROM SystemIndex WHERE SCOPE='file:{home}'")) };
        eprintln!("index query ok: {}, rows: {}", rows.is_ok(), rows.map(|r| r.len()).unwrap_or(0));
        let out = files("ntuser");
        let n = serde_json::from_str::<Vec<Value>>(&out).map(|v| v.len()).unwrap_or(0);
        eprintln!("files(\"ntuser\"): {n} results");
    }
}
