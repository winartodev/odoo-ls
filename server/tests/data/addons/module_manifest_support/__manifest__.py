{
    'name': 'Manifest Support',
    'version': '1.0',
    'category': 'Manifest Support Category',
    'depends': ['module_manifest_support_dep'],
    'auto_install': ['module_manifest_support_dep'],
    'pre_init_hook': 'pre_init',
    'post_init_hook': 'post_init',
    'uninstall_hook': 'uninstall',
    'post_load': 'post_load',
    'installable': True,
}
