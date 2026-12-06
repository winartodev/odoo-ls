from odoo import models


class ContextKeyDepUser(models.Model):
    _name = 'context.key.dep.user'
    _description = 'Context key users in a dependent module'

    def use_context(self):
        own = self.with_context(ck_dep_key=1)
        return own.env.context.get('ck_')
