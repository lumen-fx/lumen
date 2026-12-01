# The `style` attribute holds CSS; the typography role moved to `type-role`

`style` on an element now takes CSS declarations, as in HTML:
`style="display: none; color: #e66"`. The declarations win over every
stylesheet rule, and a script's `element.style` starts from them. Before this,
`style` named a typography role such as `title-lg`, and any other value did
nothing.

This affects you if your markup sizes text with a role. A role name in `style`
is now read as a declaration list, warns that it is not a `property: value`
declaration, and sets no size. Move the role to `type-role`, which takes the
same role names:

```html
<!-- before -->
<label style="title-lg" text="Settings"/>

<!-- after -->
<label type-role="title-lg" text="Settings"/>
```

A `style` value that was CSS all along, which used to be ignored, now
applies. Check that the declarations in it are the ones you want.
