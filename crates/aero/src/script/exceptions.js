// Basic WebIDL DOMException identity and legacy codes. Structured cloning and
// generated exception conversion remain part of the future bindings work.
const exceptionSlots = K.table('exceptions');
const exceptionCodes = Object.freeze(Object.assign(Object.create(null), {IndexSizeError:1, DOMStringSizeError:2,
  HierarchyRequestError:3, WrongDocumentError:4, InvalidCharacterError:5,
  NoDataAllowedError:6, NoModificationAllowedError:7, NotFoundError:8,
  NotSupportedError:9, InUseAttributeError:10, InvalidStateError:11, SyntaxError:12,
  InvalidModificationError:13, NamespaceError:14, InvalidAccessError:15,
  ValidationError:16, TypeMismatchError:17, SecurityError:18, NetworkError:19,
  AbortError:20, URLMismatchError:21, QuotaExceededError:22, TimeoutError:23,
  InvalidNodeTypeError:24, DataCloneError:25}));
const exceptionString = value => {
  if (typeof value === 'symbol') throw new TypeError('cannot convert a symbol to DOMString');
  return String(value);
};
const exceptionState = object => {
  if (!exceptionSlots.has(object)) throw new TypeError('Illegal invocation');
  return exceptionSlots.get(object);
};
class DOMException extends Error {
  constructor(message = '', name = 'Error') {
    const text = exceptionString(message), kind = exceptionString(name);
    super(text); delete this.message;
    exceptionSlots.set(this, {message:text, name:kind});
  }
  get name() { return exceptionState(this).name; }
  get message() { return exceptionState(this).message; }
  get code() { return exceptionCodes[exceptionState(this).name] ?? 0; }
}
for (const [index, name] of ['INDEX_SIZE_ERR','DOMSTRING_SIZE_ERR','HIERARCHY_REQUEST_ERR',
  'WRONG_DOCUMENT_ERR','INVALID_CHARACTER_ERR','NO_DATA_ALLOWED_ERR','NO_MODIFICATION_ALLOWED_ERR',
  'NOT_FOUND_ERR','NOT_SUPPORTED_ERR','INUSE_ATTRIBUTE_ERR','INVALID_STATE_ERR','SYNTAX_ERR',
  'INVALID_MODIFICATION_ERR','NAMESPACE_ERR','INVALID_ACCESS_ERR','VALIDATION_ERR',
  'TYPE_MISMATCH_ERR','SECURITY_ERR','NETWORK_ERR','ABORT_ERR','URL_MISMATCH_ERR',
  'QUOTA_EXCEEDED_ERR','TIMEOUT_ERR','INVALID_NODE_TYPE_ERR','DATA_CLONE_ERR'].entries()) {
  Object.defineProperty(DOMException, name, {value:index+1, enumerable:true});
  Object.defineProperty(DOMException.prototype, name, {value:index+1, enumerable:true});
}
for (const name of ['name','message','code']) {
  const descriptor = Object.getOwnPropertyDescriptor(DOMException.prototype, name);
  Object.defineProperty(DOMException.prototype, name, {...descriptor, enumerable:true});
}
Object.defineProperty(DOMException.prototype, Symbol.toStringTag, {value:'DOMException', configurable:true});
Object.assign(globalThis, {DOMException});
