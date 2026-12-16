//! WASI command host with fresh memory, bounded JSON and optional HTTP.
mod error;

use base64::{Engine as _, engine::general_purpose::STANDARD};
pub(crate) use error::Error;
use forskap_plugin::{MAX_MESSAGE, PROTOCOL};
pub(crate) use forskap_plugin::{digest, extract};
use reqwest::{Url, cookie::Jar};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    io,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
use tokio::sync::OnceCell;
use wasmtime::{Caller, Config, Engine, Linker, Module, Store, StoreLimits, StoreLimitsBuilder};
use wasmtime_wasi::{
    I32Exit, WasiCtxBuilder,
    p1::{self, WasiP1Ctx},
    p2::pipe::{MemoryInputPipe, MemoryOutputPipe},
};

const MAX_ERROR: usize = 4096;
type Headers = BTreeMap<String, Vec<String>>;
type Result<T> = std::result::Result<T, Error>;

pub(crate) fn encode(value: &impl Serialize, label: &'static str) -> Result<Vec<u8>> {
    struct Bounded(Vec<u8>);
    impl io::Write for Bounded {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            if data.len() > MAX_MESSAGE - self.0.len() {
                return Err(io::Error::new(
                    io::ErrorKind::FileTooLarge,
                    "message exceeds 8 MiB",
                ));
            }
            self.0.extend_from_slice(data);
            Ok(data.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut bytes = Bounded(Vec::new());
    serde_json::to_writer(&mut bytes, value).map_err(|source| Error::Encode { label, source })?;
    Ok(bytes.0)
}

#[derive(Deserialize)]
pub(crate) struct Request {
    pub method: String,
    pub url: String,
    #[serde(default)]
    pub headers: Headers,
    pub body: String,
}

#[derive(Serialize)]
pub(crate) struct Response {
    pub status: u16,
    pub headers: Headers,
    pub body: String,
}

#[async_trait::async_trait]
pub(crate) trait Transport: Send + Sync {
    async fn exchange(&mut self, request: Request) -> Result<Response>;
}

pub(crate) struct Http {
    client: reqwest::Client,
    origins: Vec<Url>,
    host_cookies: bool,
}

impl Http {
    #[cfg(test)]
    pub fn new(origin: &str) -> Result<Self> {
        Self::client(&[origin.to_owned()], None)
    }

    pub fn scoped(origins: &[String], jar: Arc<Jar>) -> Result<Self> {
        Self::client(origins, Some(jar))
    }

    fn client(origins: &[String], jar: Option<Arc<Jar>>) -> Result<Self> {
        let mut allowed = Vec::new();
        for origin in origins {
            let url: Url = origin.parse().map_err(Error::Origin)?;
            if !Self::http_url(&url)
                || url.path() != "/"
                || url.query().is_some()
                || url.fragment().is_some()
            {
                return Err(Error::InvalidOrigin);
            }
            allowed.push(url);
        }
        // The guest handles redirects. Every hop comes back through the origin check.
        let mut client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(30));
        let host_cookies = jar.is_some();
        if let Some(jar) = jar {
            client = client.cookie_provider(jar);
        }
        Ok(Self {
            client: client.build()?,
            origins: allowed,
            host_cookies,
        })
    }

    fn http_url(url: &Url) -> bool {
        matches!(url.scheme(), "http" | "https")
            && url.username().is_empty()
            && url.password().is_none()
    }
}

#[async_trait::async_trait]
impl Transport for Http {
    async fn exchange(&mut self, request: Request) -> Result<Response> {
        let url: Url = request.url.parse().map_err(Error::RequestUrl)?;
        if !Self::http_url(&url)
            || !self
                .origins
                .iter()
                .any(|allowed| allowed.origin() == url.origin())
        {
            return Err(Error::UnauthorizedOrigin);
        }
        let mut builder = self.client.request(request.method.parse()?, url);
        for (name, values) in request.headers {
            let name = http::HeaderName::try_from(name)?;
            // reqwest supplies authority, framing, and supported compression.
            if matches!(
                name.as_str(),
                "host"
                    | "content-length"
                    | "transfer-encoding"
                    | "connection"
                    | "accept-encoding"
                    | "proxy-authorization"
            ) || (self.host_cookies && name == http::header::COOKIE)
            {
                continue;
            }
            for value in values {
                builder = builder.header(&name, value);
            }
        }
        let request_body = STANDARD.decode(request.body)?;
        if request_body.len() > MAX_MESSAGE / 2 {
            return Err(Error::LimitExceeded("HTTP request body exceeds 4 MiB"));
        }
        let mut reply = builder
            .body(request_body)
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        let status = reply.status().as_u16();
        let mut headers = Headers::new();
        for (key, value) in reply.headers() {
            if self.host_cookies && key == http::header::SET_COOKIE {
                continue;
            }
            headers
                .entry(key.to_string())
                .or_default()
                .push(value.to_str()?.to_owned());
        }
        let mut body = Vec::new();
        while let Some(chunk) = reply.chunk().await.map_err(reqwest::Error::without_url)? {
            if body.len() + chunk.len() > MAX_MESSAGE / 2 {
                return Err(Error::LimitExceeded("HTTP response body exceeds 4 MiB"));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(Response {
            status,
            headers,
            body: STANDARD.encode(body),
        })
    }
}

struct State {
    wasi: WasiP1Ctx,
    transport: Option<Box<dyn Transport>>,
    limits: StoreLimits,
}

async fn exchange(
    mut caller: Caller<'_, State>,
    (ptr, len, dest, capacity): (u32, u32, u32, u32),
) -> wasmtime::Result<i32> {
    let mem = caller
        .get_export("memory")
        .and_then(|e| e.into_memory())
        .ok_or(Error::InvalidRequest("provider has no memory"))?;
    let (data, state) = mem.data_and_store_mut(&mut caller);
    let transport = state.transport.as_mut().ok_or(Error::HttpAccessDenied)?;
    if (len as usize) > MAX_MESSAGE {
        return Err(Error::LimitExceeded("HTTP request exceeds 8 MiB").into());
    }
    let range = ptr as usize
        ..(ptr as usize)
            .checked_add(len as usize)
            .ok_or(Error::InvalidRequest("invalid provider pointer"))?;
    let request = serde_json::from_slice(
        data.get(range)
            .ok_or(Error::InvalidRequest("invalid provider request buffer"))?,
    )
    .map_err(Error::RequestJson)?;
    let reply = match transport.exchange(request).await {
        Ok(response) => encode(&response, "HTTP response")?,
        Err(error) => {
            // A response timeout leaves the outcome of a write unknown.
            let not_connected = matches!(&error, Error::Client(e) if e.is_connect());
            encode(
                &serde_json::json!({"error": error.to_string(), "not_connected":not_connected}),
                "HTTP error",
            )?
        }
    };
    if reply.len() > capacity as usize {
        return Err(Error::LimitExceeded("provider response exceeds buffer").into());
    }
    mem.write(&mut caller, dest as usize, &reply)?;
    Ok(reply.len() as i32)
}

pub(crate) struct Plugin {
    source: Arc<Vec<u8>>,
    module: Arc<OnceCell<Module>>,
}

fn engine() -> Result<Engine> {
    let mut config = Config::new();
    config
        .async_support(true)
        .consume_fuel(true)
        .cranelift_opt_level(wasmtime::OptLevel::None);
    Engine::new(&config).map_err(Error::Setup)
}

fn linker(engine: &Engine) -> Result<Linker<State>> {
    let mut linker = Linker::new(engine);
    p1::add_to_linker_async(&mut linker, |s: &mut State| &mut s.wasi).map_err(Error::Setup)?;
    linker
        .func_wrap_async("forskap_v1", "http_exchange", |caller, args| {
            Box::new(exchange(caller, args))
        })
        .map_err(Error::Setup)?;
    Ok(linker)
}

impl Plugin {
    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        Self::from_shared(Arc::new(bytes))
    }

    fn from_shared(bytes: Arc<Vec<u8>>) -> Self {
        // Share compilation across handles without pinning removed plugins.
        static MODULES: Mutex<BTreeMap<String, Weak<OnceCell<Module>>>> =
            Mutex::new(BTreeMap::new());
        let key = digest(&bytes);
        let mut modules = MODULES.lock().unwrap();
        modules.retain(|_, module| module.strong_count() != 0);
        let module = modules
            .get(&key)
            .and_then(Weak::upgrade)
            .unwrap_or_else(|| {
                let module = Arc::default();
                modules.insert(key, Arc::downgrade(&module));
                module
            });
        Self {
            source: bytes,
            module,
        }
    }

    pub async fn call(
        &self,
        operation: &str,
        handler: &str,
        input: Value,
        http: Option<Http>,
    ) -> Result<Value> {
        self.call_with_transport(
            operation,
            handler,
            input,
            http.map(|http| Box::new(http) as _),
        )
        .await
    }

    pub async fn call_with_transport(
        &self,
        operation: &str,
        handler: &str,
        input: Value,
        transport: Option<Box<dyn Transport>>,
    ) -> Result<Value> {
        #[derive(Serialize)]
        struct Invocation<'a> {
            protocol: &'a str,
            operation: &'a str,
            handler: &'a str,
            input: Value,
        }
        let transport = match operation {
            #[cfg(test)]
            "describe" => None,
            "query" | "prepare" => None,
            "fetch" | "authenticate" | "execute" => transport,
            _ => return Err(Error::UnsupportedOperation),
        };
        if !input.is_object() {
            return Err(Error::InvalidInput);
        }
        let request = Invocation {
            protocol: PROTOCOL,
            operation,
            handler,
            input,
        };
        let result: Value = self.invoke_inner(&request, transport).await?;
        if !result.is_object() {
            return Err(Error::InvalidResult);
        }
        Ok(result)
    }

    async fn invoke_inner<O: DeserializeOwned>(
        &self,
        input: &impl Serialize,
        transport: Option<Box<dyn Transport>>,
    ) -> Result<O> {
        #[derive(Deserialize)]
        #[serde(rename_all = "lowercase")]
        enum Reply<T> {
            Result(T),
            Error(String),
        }
        let output = self.run(encode(input, "plugin input")?, transport).await?;
        match serde_json::from_slice(&output).map_err(Error::Decode)? {
            Reply::Result(result) => Ok(result),
            Reply::Error(message) if message.len() > MAX_ERROR => {
                Err(Error::LimitExceeded("plugin error exceeds 4 KiB"))
            }
            Reply::Error(message) if message.trim().is_empty() => Err(Error::EmptyGuestMessage),
            Reply::Error(_) => Err(Error::Provider),
        }
    }

    /// Resolve imports and check the WASI entry point without executing the candidate.
    pub(crate) async fn validated(bytes: Vec<u8>) -> Result<Arc<Self>> {
        let plugin = Arc::new(Self::from_bytes(bytes));
        let module = plugin.compiled().await?;
        linker(module.engine())?
            .instantiate_pre(module)
            .map_err(Error::Link)?;
        if !matches!(module.get_export("_start"),Some(wasmtime::ExternType::Func(f))
            if f.params().len() == 0 && f.results().len() == 0)
        {
            return Err(Error::MissingEntryPoint);
        }
        // WASI resolves guest memory when fd_write runs, after linking.
        if !matches!(
            module.get_export("memory"),
            Some(wasmtime::ExternType::Memory(_))
        ) {
            return Err(Error::MissingMemory);
        }
        Ok(plugin)
    }

    async fn compiled(&self) -> Result<&Module> {
        self.module
            .get_or_try_init(|| async {
                let source = self.source.clone();
                tokio::task::spawn_blocking(move || {
                    let engine = engine()?;
                    Module::from_binary(&engine, &source).map_err(Error::Compile)
                })
                .await?
            })
            .await
    }

    async fn run(&self, input: Vec<u8>, transport: Option<Box<dyn Transport>>) -> Result<Vec<u8>> {
        let module = self.compiled().await?;
        let engine = module.engine();
        let linker = linker(engine)?;
        // Keep one overflow byte even if the guest ignores a failed write.
        let stdout = MemoryOutputPipe::new(MAX_MESSAGE + 1);
        let wasi = WasiCtxBuilder::new()
            .arg("provider")
            .stdin(MemoryInputPipe::new(input))
            .stdout(stdout.clone())
            .allow_tcp(false)
            .allow_udp(false)
            .build_p1();
        let mut store = Store::new(
            engine,
            State {
                wasi,
                transport,
                limits: StoreLimitsBuilder::new()
                    .memory_size(forskap_plugin::MAX_MEMORY)
                    .memories(1)
                    .tables(forskap_plugin::MAX_TABLES)
                    .table_elements(forskap_plugin::MAX_TABLE_ELEMENTS)
                    .build(),
            },
        );
        store.limiter(|s| &mut s.limits);
        store.set_fuel(20_000_000_000).map_err(Error::Setup)?;
        store
            .fuel_async_yield_interval(Some(1_000_000))
            .map_err(Error::Setup)?;
        let execution = tokio::time::timeout(Duration::from_secs(180), async {
            let instance = linker
                .instantiate_pre(module)
                .map_err(Error::Link)?
                .instantiate_async(&mut store)
                .await
                .map_err(Error::execution)?;
            match instance
                .get_typed_func::<(), ()>(&mut store, "_start")
                .map_err(Error::Link)?
                .call_async(&mut store, ())
                .await
            {
                Err(err) if err.downcast_ref::<I32Exit>().is_some_and(|e| e.0 == 0) => Ok(()),
                other => other.map_err(Error::execution),
            }
        })
        .await;
        drop(store);
        let output = stdout.try_into_inner().ok_or(Error::OutputInUse)?;
        if output.len() > MAX_MESSAGE {
            return Err(Error::LimitExceeded("plugin output exceeds 8 MiB"));
        }
        execution??;
        if output.is_empty() {
            return Err(Error::NoResult);
        }
        Ok(output.into())
    }
}

#[cfg(test)]
mod tests;
