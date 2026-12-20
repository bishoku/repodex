//! Declared Spring metadata only. Never select an active bean or resolve a property value.
use super::persistence::{annotations, arg, field, kind, literal, nodes, value};
use super::*;

#[derive(Default, Clone, Debug)]
pub(crate) struct Facts {
    pub routes: HashMap<String, Vec<String>>,
    pub edges: Vec<(&'static str, String, String)>,
    pub keys: Vec<(&'static str, String, String)>,
    pub derived: Vec<(String, String, String)>,
    pub partial: bool,
}

impl JavaFile {
    // Explicit imports win over wildcards, including a foreign annotation
    // with the same simple name as one of Spring's annotations.
    pub(crate) fn resolves_type(&self, ty: &str, full: &str) -> bool {
        if ty.contains('.') {
            return ty == full;
        }
        let Some((pkg, name)) = full.rsplit_once('.') else {
            return self.package.is_none() && ty == full;
        };
        if name != ty {
            return false;
        }
        let mut wildcard = false;
        for i in self.imports.iter().filter(|i| !i.is_static) {
            if i.wildcard {
                wildcard |= i.path == pkg
            } else if i.path.rsplit('.').next() == Some(ty) {
                return i.path == full;
            }
        }
        wildcard || self.package.as_deref() == Some(pkg)
    }

    fn annotation(&self, a: Node<'_>, b: &[u8]) -> bool {
        let name = kind(a, b);
        let pkg = match name {
            "Controller" | "Component" | "Repository" | "Service" => {
                "org.springframework.stereotype"
            }
            "RestController" | "RequestMapping" | "GetMapping" | "PostMapping" | "PatchMapping"
            | "PutMapping" | "DeleteMapping" => "org.springframework.web.bind.annotation",
            "Configuration" | "Bean" => "org.springframework.context.annotation",
            "ConfigurationProperties" => "org.springframework.boot.context.properties",
            "Autowired" | "Value" => "org.springframework.beans.factory.annotation",
            "Inject" => "jakarta.inject",
            "Resource" => "jakarta.annotation",
            "RequiredArgsConstructor" | "AllArgsConstructor" | "NonNull" => "lombok",
            _ => return false,
        };
        self.resolves_type(field(a, "name", b), &format!("{pkg}.{name}"))
    }
}

fn values(n: Node<'_>, b: &[u8]) -> Vec<String> {
    if n.kind() == "element_value_array_initializer" {
        nodes(n).take(16).filter_map(|x| literal(x, b)).collect()
    } else {
        literal(n, b).into_iter().collect()
    }
}

fn mapping<'t>(n: Node<'t>, b: &[u8], j: &JavaFile) -> Option<Node<'t>> {
    annotations(n).find(|&a| {
        matches!(
            kind(a, b),
            "RequestMapping"
                | "GetMapping"
                | "PostMapping"
                | "PatchMapping"
                | "PutMapping"
                | "DeleteMapping"
        ) && j.annotation(a, b)
    })
}

fn paths(a: Node<'_>, b: &[u8]) -> Vec<String> {
    arg(a, "path", b)
        .or_else(|| arg(a, "value", b))
        .map(|v| values(v, b))
        .unwrap_or_else(|| vec![String::new()])
}

fn methods<'a>(a: Node<'_>, b: &'a [u8]) -> Vec<&'a str> {
    match kind(a, b) {
        "GetMapping" => vec!["GET"],
        "PostMapping" => vec!["POST"],
        "DeleteMapping" => vec!["DELETE"],
        "PatchMapping" => vec!["PATCH"],
        "PutMapping" => vec!["PUT"],
        _ => {
            let Some(m) = arg(a, "method", b) else {
                return vec![];
            };
            node_text(m, b)
                .trim_matches(['{', '}'])
                .split(',')
                .take(8)
                .filter_map(|v| v.trim().rsplit('.').next())
                .filter(|s| {
                    matches!(
                        *s,
                        "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS" | "TRACE"
                    )
                })
                .collect()
        }
    }
}

fn routes(class: Node<'_>, method: Node<'_>, b: &[u8], j: &JavaFile, f: &mut Facts, owner: &str) {
    let Some(a) = mapping(method, b, j) else {
        return;
    };
    let parent = mapping(class, b, j);
    let bases = parent
        .map(|p| paths(p, b))
        .unwrap_or_else(|| vec![String::new()]);
    let suffixes = paths(a, b);
    let mut verbs = methods(a, b);
    if let Some(p) = parent {
        verbs.extend(methods(p, b))
    }
    if verbs.is_empty() {
        verbs.push("ANY")
    }
    let mut results = Vec::new();
    for base in bases {
        for suffix in &suffixes {
            if base.len() + suffix.len() > 512 || results.len() >= 32 {
                f.partial = true;
                break;
            }
            let mut path = base.trim_matches('/').to_owned();
            if !suffix.is_empty() {
                if !path.is_empty() {
                    path.push('/')
                }
                path.push_str(suffix.trim_start_matches('/'));
            } else if base.ends_with('/') && !path.is_empty() {
                path.push('/')
            }
            for verb in &verbs {
                let route = format!("{verb} /{path}");
                if !results.contains(&route) {
                    results.push(route)
                }
            }
        }
    }
    if !results.is_empty() {
        f.routes.insert(owner.into(), results);
    }
}

fn injection(n: Node<'_>, b: &[u8], j: &JavaFile) -> bool {
    annotations(n)
        .any(|a| matches!(kind(a, b), "Autowired" | "Resource" | "Inject") && j.annotation(a, b))
}

fn property(n: Node<'_>, b: &[u8], j: &JavaFile, f: &mut Facts, owner: &str) -> bool {
    let mut found = false;
    for a in annotations(n).filter(|&a| kind(a, b) == "Value" && j.annotation(a, b)) {
        found = true;
        let Some(v) = value(a, "value", b) else {
            continue;
        };
        for tail in v.split("${").skip(1).take(8) {
            if let Some((key, _)) = tail.split_once([':', '}']) {
                if !key.is_empty()
                    && key.len() <= 256
                    && key
                        .chars()
                        .all(|c| c.is_alphanumeric() || "._-".contains(c))
                {
                    f.keys.push(("VALUE", key.into(), owner.into()));
                }
            }
        }
    }
    found
}

fn repository(class: Node<'_>, b: &[u8], j: &JavaFile) -> Option<String> {
    if class.kind() != "interface_declaration" {
        return None;
    }
    let clause = nodes(class).find(|n| n.kind() == "extends_interfaces")?;
    let list = nodes(clause).find(|n| n.kind() == "type_list")?;
    for base in nodes(list) {
        let text = type_text(base, b);
        let Some((ty, args)) = text.split_once('<') else {
            continue;
        };
        if [
            "org.springframework.data.jpa.repository.JpaRepository",
            "org.springframework.data.repository.CrudRepository",
            "org.springframework.data.repository.PagingAndSortingRepository",
        ]
        .iter()
        .any(|full| j.resolves_type(ty, full))
        {
            let (entity, _) = args.split_once(',')?;
            return (!entity.contains('<')).then(|| entity.to_owned());
        }
    }
    None
}

pub(super) fn collect(
    class: Node<'_>,
    b: &[u8],
    name: &str,
    members: &[SymbolNode],
    j: &mut JavaFile,
) {
    let Some(body) = class.child_by_field_name("body") else {
        return;
    };
    // Primitive-only classes have no candidate types. Inspect compact
    // signatures first so their method bodies need no second traversal.
    if !j.inheritance.contains_key(name)
        && !node_text(class, b).contains('@')
        && members.iter().all(|s| {
            !s.signature
                .bytes()
                .any(|c| c.is_ascii_uppercase() || c == b'.' || !c.is_ascii())
        })
    {
        return;
    }
    let repo = repository(class, b, j);
    let anns: Vec<_> = annotations(class).filter(|&a| j.annotation(a, b)).collect();
    let has = |key: &str| anns.iter().any(|&a| kind(a, b) == key);
    let controller = has("RestController") || has("Controller");
    let component = controller
        || has("Service")
        || has("Repository")
        || has("Component")
        || has("Configuration");
    let prefix = anns
        .iter()
        .find(|&&a| kind(a, b) == "ConfigurationProperties")
        .and_then(|&a| value(a, "prefix", b).or_else(|| value(a, "value", b)));
    let mut f = j.spring.take().unwrap_or_default();
    if let Some(p) = &prefix {
        f.keys.push(("PREFIX", p.clone(), name.into()))
    }
    if let Some(parents) = j.inheritance.get(name) {
        for (label, types) in [
            ("IMPLEMENTS", &parents.implements),
            ("EXTENDS", &parents.extends),
        ] {
            for ty in types {
                f.edges.push((
                    label,
                    ty.split('<').next().unwrap_or(ty).into(),
                    name.into(),
                ))
            }
        }
    }
    let single = component
        && nodes(body)
            .filter(|n| n.kind() == "constructor_declaration")
            .take(2)
            .count()
            == 1;
    let mut methods = members.iter().filter(|m| m.java_method.is_some());
    for item in nodes(body) {
        if f.edges.len() + f.keys.len() + f.routes.len() + f.derived.len() >= 2048 {
            f.partial = true;
            break;
        }
        let ty = field(item, "type", b);
        let simple = ty.split('<').next().unwrap_or(ty);
        match item.kind() {
            "field_declaration" => {
                let mods = nodes(item)
                    .find(|x| x.kind() == "modifiers")
                    .map(|x| node_text(x, b))
                    .unwrap_or("");
                let modifier = |key| mods.split_whitespace().any(|s| s == key);
                for d in nodes(item).filter(|d| d.kind() == "variable_declarator") {
                    let id = field(d, "name", b);
                    let owner = qualify(Some(name), id);
                    if let Some(p) = &prefix {
                        if !modifier("static") {
                            f.keys
                                .push(("PROPERTY", format!("{p}.{id}"), owner.clone()))
                        }
                    }
                    if property(item, b, j, &mut f, &owner) {
                        continue;
                    }
                    let required = modifier("final")
                        || annotations(item).any(|a| kind(a, b) == "NonNull" && j.annotation(a, b));
                    let lombok = component
                        && !modifier("static")
                        && (has("AllArgsConstructor")
                            || (has("RequiredArgsConstructor")
                                && required
                                && d.child_by_field_name("value").is_none()));
                    let label = if injection(item, b, j) {
                        "INJECT"
                    } else if lombok {
                        "CANDIDATE INJECT"
                    } else {
                        "TYPE"
                    };
                    if simple.starts_with(char::is_uppercase) || simple.contains('.') {
                        f.edges.push((label, simple.into(), owner))
                    }
                }
            }
            "method_declaration" | "constructor_declaration" => {
                let Some(sym) = methods.next() else { continue };
                if !component
                    && repo.is_none()
                    && sym.annotations.is_empty()
                    && !simple.starts_with(char::is_uppercase)
                    && !simple.contains('.')
                    && sym
                        .java_method
                        .as_ref()
                        .is_some_and(|m| m.parameters == "()")
                {
                    continue;
                }
                let bean = annotations(item).any(|a| kind(a, b) == "Bean" && j.annotation(a, b));
                if !ty.is_empty()
                    && (bean || simple.starts_with(char::is_uppercase) || simple.contains('.'))
                {
                    f.edges.push((
                        if bean { "BEAN" } else { "TYPE" },
                        simple.into(),
                        sym.lookup_name(),
                    ))
                }
                let inject = bean
                    || injection(item, b, j)
                    || (single && item.kind() == "constructor_declaration");
                let owner = sym.lookup_name();
                if controller {
                    routes(class, item, b, j, &mut f, &owner)
                }
                if let Some(entity) = &repo {
                    if sym.name.contains("By")
                        && item.child_by_field_name("body").is_none()
                        && !annotations(item)
                            .any(|a| matches!(kind(a, b), "Query" | "NativeQuery" | "Procedure"))
                    {
                        f.derived
                            .push((entity.clone(), sym.name.clone(), owner.clone()));
                    }
                }
                if let Some(params) = item.child_by_field_name("parameters") {
                    for param in nodes(params) {
                        if property(param, b, j, &mut f, &owner) {
                            continue;
                        }
                        let t = field(param, "type", b).split('<').next().unwrap_or("");
                        if t.starts_with(char::is_uppercase) || t.contains('.') {
                            f.edges.push((
                                if inject { "INJECT" } else { "TYPE" },
                                t.into(),
                                owner.clone(),
                            ))
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if f.partial
        || !f.edges.is_empty()
        || !f.keys.is_empty()
        || !f.routes.is_empty()
        || !f.derived.is_empty()
    {
        j.spring = Some(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mvc_mappings_preserve_templates_and_limit_runtime_assumptions() {
        let idx = parse_file_index(
            "Api.java",
            r#"
import org.springframework.web.bind.annotation.*;
@RestController @RequestMapping(path={"/api", "/v2"})
class Api {
 @RequestMapping(value={"/orders","/other"},method={RequestMethod.POST, RequestMethod.PUT})
 void write(){}
 @GetMapping(path="/orders/{id}",version="1.2") void read(){}
 @RequestMapping void any(){}
 @GetMapping(Paths.DYNAMIC) void dynamic(){}
}
"#,
        );
        let f = idx.java.unwrap().spring.unwrap();
        assert_eq!(f.routes["Api.write"].len(), 8);
        assert!(f.routes["Api.write"].contains(&"POST /api/orders".into()));
        assert_eq!(
            f.routes["Api.read"],
            ["GET /api/orders/{id}", "GET /v2/orders/{id}"]
        );
        assert_eq!(f.routes["Api.any"], ["ANY /api", "ANY /v2"]);
        assert!(!f.routes.contains_key("Api.dynamic"));
    }

    #[test]
    fn foreign_annotations_are_not_spring_evidence() {
        let idx = parse_file_index(
            "Other.java",
            r#"
import org.springframework.web.bind.annotation.*;
import example.RestController;
import example.Autowired;
@RestController class Other {
 @Autowired ServiceThing dep;
 @GetMapping("/fake") void read(){}
}"#,
        );
        let f = idx.java.unwrap().spring.unwrap();
        assert!(f.routes.is_empty());
        assert!(f.edges.iter().all(|(label, _, _)| *label == "TYPE"));
    }
}
