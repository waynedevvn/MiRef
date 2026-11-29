//! Small read-only adapter: the existing PureRef decoder runs unchanged in a
//! browser worker. SQLite lives in sql.js; blobs cross this boundary as bytes.
use anyhow::{Result, bail};
use js_sys::{Array, Uint8Array};
use wasm_bindgen::prelude::*;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(catch, js_namespace = globalThis, js_name = mirefSqlOpen)]
    fn open(bytes: &[u8]) -> std::result::Result<JsValue, JsValue>;
    #[wasm_bindgen(catch, js_namespace = globalThis, js_name = mirefSqlPrepare)]
    fn prepare(db: &JsValue, sql: &str) -> std::result::Result<JsValue, JsValue>;
    #[wasm_bindgen(catch, js_namespace = globalThis, js_name = mirefSqlNext)]
    fn next(stmt: &JsValue) -> std::result::Result<JsValue, JsValue>;
    #[wasm_bindgen(js_namespace = globalThis, js_name = mirefSqlFree)]
    fn free(stmt: &JsValue);
    #[wasm_bindgen(js_namespace = globalThis, js_name = mirefSqlClose)]
    fn close(db: &JsValue);
}
fn err(v: JsValue) -> anyhow::Error {
    anyhow::anyhow!("SQLite: {v:?}")
}
pub struct Connection(JsValue);
impl Connection {
    pub fn open(bytes: &[u8]) -> Result<Self> {
        Ok(Self(open(bytes).map_err(err)?))
    }
    pub fn prepare(&self, sql: &str) -> Result<Statement> {
        Ok(Statement(prepare(&self.0, sql).map_err(err)?))
    }
    pub fn query_row<T>(
        &self,
        sql: &str,
        _: [(); 0],
        f: impl FnOnce(&Row) -> Result<T>,
    ) -> Result<T> {
        let mut stmt = self.prepare(sql)?;
        let mut rows = stmt.query([])?;
        f(rows
            .next()?
            .ok_or_else(|| anyhow::anyhow!("Missing SQLite row"))?)
    }
}
impl Drop for Connection {
    fn drop(&mut self) {
        close(&self.0);
    }
}
pub struct Statement(JsValue);
impl Statement {
    pub fn query(&mut self, _: [(); 0]) -> Result<Rows<'_>> {
        Ok(Rows {
            stmt: self,
            row: None,
        })
    }
}
impl Drop for Statement {
    fn drop(&mut self) {
        free(&self.0);
    }
}
pub struct Rows<'a> {
    stmt: &'a Statement,
    row: Option<Row>,
}
impl Rows<'_> {
    pub fn next(&mut self) -> Result<Option<&Row>> {
        let value = next(&self.stmt.0).map_err(err)?;
        self.row = if value.is_null() {
            None
        } else {
            let mut values = Vec::new();
            for v in Array::from(&value).iter() {
                values.push(if v.is_null() {
                    Cell::Null
                } else if let Some(s) = v.as_string() {
                    Cell::Text(s)
                } else if let Some(n) = v.as_f64() {
                    Cell::Number(n)
                } else if v.is_instance_of::<Uint8Array>() {
                    Cell::Blob(Uint8Array::new(&v).to_vec())
                } else {
                    bail!("Invalid SQLite cell")
                });
            }
            Some(Row(values))
        };
        Ok(self.row.as_ref())
    }
}
enum Cell {
    Null,
    Text(String),
    Number(f64),
    Blob(Vec<u8>),
}
pub struct Row(Vec<Cell>);
#[derive(Debug)]
pub enum ValueRef<'a> {
    Null,
    Text(&'a [u8]),
    Integer(i64),
    Real(f64),
    Blob(&'a [u8]),
}
impl ValueRef<'_> {
    pub fn data_type(&self) -> &'static str {
        match self {
            Self::Null => "null",
            Self::Text(_) => "text",
            Self::Integer(_) => "integer",
            Self::Real(_) => "real",
            Self::Blob(_) => "blob",
        }
    }
}
pub trait FromCell: Sized {
    fn from_cell(value: ValueRef<'_>) -> Result<Self>;
}
impl FromCell for String {
    fn from_cell(v: ValueRef<'_>) -> Result<Self> {
        if let ValueRef::Text(s) = v {
            Ok(std::str::from_utf8(s)?.to_owned())
        } else {
            bail!("Expected text")
        }
    }
}
impl FromCell for i64 {
    fn from_cell(v: ValueRef<'_>) -> Result<Self> {
        if let ValueRef::Integer(n) = v {
            Ok(n)
        } else {
            bail!("Expected integer")
        }
    }
}
impl FromCell for f64 {
    fn from_cell(v: ValueRef<'_>) -> Result<Self> {
        match v {
            ValueRef::Integer(n) => Ok(n as f64),
            ValueRef::Real(n) => Ok(n),
            _ => bail!("Expected number"),
        }
    }
}
impl<T: FromCell> FromCell for Option<T> {
    fn from_cell(v: ValueRef<'_>) -> Result<Self> {
        if matches!(v, ValueRef::Null) {
            Ok(None)
        } else {
            T::from_cell(v).map(Some)
        }
    }
}
impl Row {
    pub fn get<I: TryInto<usize>, T: FromCell>(&self, index: I) -> Result<T> {
        T::from_cell(
            self.get_ref(
                index
                    .try_into()
                    .map_err(|_| anyhow::anyhow!("Invalid column index"))?,
            )?,
        )
    }
    pub fn get_ref(&self, index: usize) -> Result<ValueRef<'_>> {
        Ok(
            match self
                .0
                .get(index)
                .ok_or_else(|| anyhow::anyhow!("Missing SQLite column"))?
            {
                Cell::Null => ValueRef::Null,
                Cell::Text(s) => ValueRef::Text(s.as_bytes()),
                Cell::Blob(b) => ValueRef::Blob(b),
                Cell::Number(n) if n.fract() == 0. && n.abs() <= 9_007_199_254_740_991. => {
                    ValueRef::Integer(*n as i64)
                }
                Cell::Number(n) => ValueRef::Real(*n),
            },
        )
    }
}
