use std::collections::HashMap;
use std::fs;
use std::path::Path;

use syn::visit::{self, Visit};
use syn::{Expr, ExprCall, ExprMethodCall, UseTree};

#[derive(Default)]
struct Check {
    imports: HashMap<String, String>,
    in_async: bool,
    violations: Vec<String>,
}

impl Check {
    fn import(&mut self, prefix: &str, tree: &UseTree) {
        match tree {
            UseTree::Path(path) => self.import(&format!("{prefix}{}::", path.ident), &path.tree),
            UseTree::Group(group) => {
                for item in &group.items {
                    self.import(prefix, item);
                }
            }
            UseTree::Name(name) if name.ident == "self" => {
                let path = prefix.trim_end_matches("::");
                if let Some(alias) = path.rsplit("::").next() {
                    self.imports.insert(alias.to_owned(), path.to_owned());
                }
            }
            UseTree::Name(name) => {
                self.imports
                    .insert(name.ident.to_string(), format!("{prefix}{}", name.ident));
            }
            UseTree::Rename(rename) => {
                self.imports.insert(
                    rename.rename.to_string(),
                    format!("{prefix}{}", rename.ident),
                );
            }
            UseTree::Glob(_) => {}
        }
    }

    fn function(&mut self, sig: &syn::Signature, block: &syn::Block) {
        let previous = self.in_async;
        self.in_async = sig.asyncness.is_some();
        self.visit_block(block);
        self.in_async = previous;
    }

    fn resolve(&self, path: &syn::Path) -> String {
        let mut segments = path.segments.iter().map(|s| s.ident.to_string());
        let Some(first) = segments.next() else {
            return String::new();
        };
        let mut name = self.imports.get(&first).cloned().unwrap_or(first);
        for segment in segments {
            name.push_str("::");
            name.push_str(&segment);
        }
        name
    }
}

fn test_only(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path()
            .segments
            .last()
            .is_some_and(|seg| seg.ident == "test")
            || (attr.path().is_ident("cfg")
                && attr.parse_args::<syn::Ident>().is_ok_and(|id| id == "test"))
    })
}

impl<'ast> Visit<'ast> for Check {
    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        if !test_only(&item.attrs) {
            self.import("", &item.tree);
        }
    }

    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        if !test_only(&item.attrs) {
            visit::visit_item_mod(self, item);
        }
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        if !test_only(&item.attrs) {
            self.function(&item.sig, &item.block);
        }
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.function(&item.sig, &item.block);
    }

    fn visit_expr_async(&mut self, expr: &'ast syn::ExprAsync) {
        let previous = self.in_async;
        self.in_async = true;
        self.visit_block(&expr.block);
        self.in_async = previous;
    }

    fn visit_expr_call(&mut self, call: &'ast ExprCall) {
        if let Expr::Path(path) = call.func.as_ref() {
            let name = self.resolve(&path.path);
            if name.ends_with("::spawn_blocking")
                || name == "spawn_blocking"
                || name == "tokio::task::block_in_place"
            {
                let previous = self.in_async;
                self.in_async = false;
                visit::visit_expr_call(self, call);
                self.in_async = previous;
                return;
            }
            if self.in_async
                && (name.starts_with("std::fs::")
                    || name.starts_with("std::thread::sleep")
                    || name.ends_with("ServerConfig::open")
                    || name.ends_with("SharedPrefs::open"))
            {
                self.violations.push(name);
            }
        }
        visit::visit_expr_call(self, call);
    }

    fn visit_expr_method_call(&mut self, call: &'ast ExprMethodCall) {
        let name = if let Expr::Path(path) = call.receiver.as_ref() {
            path.path.get_ident().map(ToString::to_string)
        } else if let Expr::Field(field) = call.receiver.as_ref()
            && let syn::Member::Named(ident) = &field.member
        {
            Some(ident.to_string())
        } else {
            None
        };
        if self.in_async
            && let Some(name) = name
            && matches!(
                (name.as_str(), call.method.to_string().as_str()),
                ("config" | "cfg", "set" | "reset") | ("prefs", "save")
            )
        {
            self.violations.push(format!("{name}.{}", call.method));
        }
        visit::visit_expr_method_call(self, call);
    }
}

fn violations(source: &str) -> syn::Result<Vec<String>> {
    let mut check = Check::default();
    check.visit_file(&syn::parse_file(source)?);
    Ok(check.violations)
}

fn scan(dir: &Path, failures: &mut Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            if !path.ends_with("tests") {
                scan(&path, failures)?;
            }
        } else if path.extension().is_some_and(|ext| ext == "rs")
            && !path
                .file_stem()
                .is_some_and(|stem| stem.to_string_lossy().ends_with("tests"))
        {
            for call in violations(&fs::read_to_string(&path)?)? {
                failures.push(format!("{}: {call}", path.display()));
            }
        }
    }
    Ok(())
}

#[test]
fn async_runtime_avoids_blocking_io() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut failures = Vec::new();
    for entry in fs::read_dir(root).unwrap() {
        let krate = entry.unwrap().path();
        if krate.join("Cargo.toml").is_file() && krate.join("src").is_dir() {
            scan(&krate.join("src"), &mut failures).unwrap();
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn distinguishes_blocking_work_from_async_io() {
    assert_eq!(
        violations(
            r"
        use std::fs::{self, read as load};
        async fn work() {
            load(path);
            fs::write(path, data);
            prefs.save();
            tokio::fs::read(path).await;
            tokio::task::spawn_blocking(move || std::fs::read(path)).await;
        }
        fn run() { let job = async { std::thread::sleep(delay); }; }
    "
        )
        .unwrap(),
        [
            "std::fs::read",
            "std::fs::write",
            "prefs.save",
            "std::thread::sleep"
        ]
    );
}
