from odoo import models


class ContextKeyOtherUser(models.Model):
    _name = 'context.key.other.user'
    _description = 'Context key users in an unrelated module'

    def use_context(self):
        own = self.with_context(ck_other_module_key=1)
        return own.env.context.get('ck_')
