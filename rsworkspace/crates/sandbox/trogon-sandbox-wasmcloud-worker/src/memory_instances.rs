use wasmparser::{
    ComponentAlias, ComponentExternalKind, ComponentInstance, ComponentOuterAliasKind, ComponentTypeRef, Encoding,
    Instance, Parser, Payload, TypeRef,
};

use crate::{MemoryCapError, MemoryCapRejectionError};

#[derive(Default)]
struct ComponentMemory {
    modules: Vec<Option<usize>>,
    components: Vec<Option<usize>>,
    instantiated: usize,
}

impl ComponentMemory {
    fn add(&mut self, memories: Option<usize>) -> Result<(), MemoryCapError> {
        self.instantiated += memories.ok_or(MemoryCapError::Rejected(MemoryCapRejectionError::UnknownInstance))?;
        if self.instantiated > 1 {
            return Err(MemoryCapError::Rejected(MemoryCapRejectionError::MultipleMemories));
        }
        Ok(())
    }
}

pub(crate) fn check(bytes: &[u8]) -> Result<(), MemoryCapError> {
    let mut stack = Vec::<ComponentMemory>::new();
    let mut module = None;
    for payload in Parser::new(0).parse_all(bytes) {
        let payload = payload?;
        match payload {
            Payload::Version {
                encoding: Encoding::Component,
                ..
            } => stack.push(ComponentMemory::default()),
            Payload::Version {
                encoding: Encoding::Module,
                ..
            } => module = Some(0),
            Payload::MemorySection(section) => {
                if let Some(memories) = &mut module {
                    *memories += section.count() as usize;
                }
            }
            Payload::ImportSection(section) => {
                if let Some(memories) = &mut module {
                    for import in section.into_imports() {
                        if matches!(import?.ty, TypeRef::Memory(_)) {
                            *memories += 1;
                        }
                    }
                }
            }
            Payload::End(_) => {
                if let Some(memories) = module.take() {
                    if let Some(parent) = stack.last_mut() {
                        parent.modules.push(Some(memories));
                    }
                } else if let Some(child) = stack.pop()
                    && let Some(parent) = stack.last_mut()
                {
                    parent.components.push(Some(child.instantiated));
                }
            }
            other => {
                if let Some(scope) = stack.last_mut() {
                    account(scope, other)?;
                }
            }
        }
    }
    Ok(())
}

fn account(scope: &mut ComponentMemory, payload: Payload<'_>) -> Result<(), MemoryCapError> {
    match payload {
        Payload::InstanceSection(section) => {
            for instance in section {
                if let Instance::Instantiate { module_index, .. } = instance? {
                    scope.add(scope.modules.get(module_index as usize).copied().flatten())?;
                }
            }
        }
        Payload::ComponentInstanceSection(section) => {
            for instance in section {
                if let ComponentInstance::Instantiate { component_index, .. } = instance? {
                    scope.add(scope.components.get(component_index as usize).copied().flatten())?;
                }
            }
        }
        Payload::ComponentImportSection(section) => {
            for import in section {
                match import?.ty {
                    ComponentTypeRef::Module(_) => scope.modules.push(None),
                    ComponentTypeRef::Component(_) => scope.components.push(None),
                    _ => {}
                }
            }
        }
        Payload::ComponentAliasSection(section) => {
            for alias in section {
                match alias? {
                    ComponentAlias::InstanceExport {
                        kind: ComponentExternalKind::Module,
                        ..
                    }
                    | ComponentAlias::Outer {
                        kind: ComponentOuterAliasKind::CoreModule,
                        ..
                    } => scope.modules.push(None),
                    ComponentAlias::InstanceExport {
                        kind: ComponentExternalKind::Component,
                        ..
                    }
                    | ComponentAlias::Outer {
                        kind: ComponentOuterAliasKind::Component,
                        ..
                    } => scope.components.push(None),
                    _ => {}
                }
            }
        }
        Payload::ComponentExportSection(section) => {
            for export in section {
                let export = export?;
                match export.kind {
                    ComponentExternalKind::Module => scope
                        .modules
                        .push(scope.modules.get(export.index as usize).copied().flatten()),
                    ComponentExternalKind::Component => scope
                        .components
                        .push(scope.components.get(export.index as usize).copied().flatten()),
                    _ => {}
                }
            }
        }
        _ => {}
    }
    Ok(())
}
